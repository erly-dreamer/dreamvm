//! The [`TypeExpr`] -> [`Type`] walker.
//!
//! Mirrors the absform type grammar one variant at a time. The
//! fall-through for shapes we do not recognise (an unknown built-in
//! name, a malformed arity, a stray variable) is [`TypeCtx::any`]: this
//! crate never panics on a type form, so a newer OTP's grammar addition
//! degrades to `any()` rather than crashing the caller.

use std::collections::BTreeMap;

use crate::{IntBound, IntRange, MapShape, Type, TypeCtx};
use erly_etf::{BigInt, Sign};
use erly_symbols::{Atom, ModuleRef, TypeRef};
use erly_syntax::erl_ast::{FunctionTypeShape, ListKind, MapEntryKind, MapTypeEntry, TypeExpr};

use crate::spec_lower::scope::TypeParamScope;

/// Unicode maximum code point, used for `char()` / `string()`.
const UNICODE_MAX: i128 = 0x10_FFFF;

/// The enclosing-module resolution context for a `lower_spec_db` walk.
///
/// Carries the module a local type reference resolves against and a
/// name/arity index of locally-declared types. The index lets the walker
/// borrow the call's [`Atom`] while checking builtin shadowing rather than
/// cloning the full module/name identity into a temporary [`TypeRef`].
/// Threaded through the walker so an unrecognised local `Call` becomes a
/// `user_type` / `opaque` reference into this module rather than widening to
/// `any()`.
#[derive(Debug, Clone)]
pub(crate) struct LocalScope {
    module: ModuleRef,
    declarations: BTreeMap<Atom, BTreeMap<u8, LocalTypeKind>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalTypeKind {
    Transparent,
    Opaque,
}

impl LocalScope {
    pub(crate) fn new(module: ModuleRef) -> Self {
        Self {
            module,
            declarations: BTreeMap::new(),
        }
    }

    /// Register a declaration belonging to this scope's module.
    ///
    /// A `SpecDb` is module-scoped, but retaining the module comparison
    /// preserves the old full-`TypeRef` membership semantics if a manually
    /// assembled database contains a foreign type key.
    pub(crate) fn declare(&mut self, type_ref: &TypeRef, opaque: bool) {
        if type_ref.module() != &self.module {
            return;
        }
        let kind = if opaque {
            LocalTypeKind::Opaque
        } else {
            LocalTypeKind::Transparent
        };
        self.declarations
            .entry(type_ref.name().clone())
            .or_default()
            .insert(type_ref.arity(), kind);
    }

    fn declaration(&self, name: &Atom, arity: u8) -> Option<LocalTypeKind> {
        self.declarations
            .get(name)
            .and_then(|arities| arities.get(&arity))
            .copied()
    }

    fn type_ref(&self, name: &Atom, arity: u8) -> TypeRef {
        TypeRef::new(self.module.clone(), name.clone(), arity)
    }
}

/// Lower a single type form into a lattice type, resolving type
/// variables through `scope`.
///
/// LHS `-type` parameters and `when`-constraint variables bind to
/// [`crate::ParamId`]s via the scope; an unbound variable falls
/// back to [`TypeCtx::any`]. Unrecognised / forward-compatible shapes
/// also lower to `any()` -- this function never panics on a type form.
///
/// Named record types and the predefined `record()` type lower to
/// `any()`. A local name can refer to a native record, and the lattice
/// has no native record kind.
///
/// This bare entry point has no enclosing-module context: an
/// unrecognised local type call (a reference to a user `-type` alias)
/// lowers to `any()`, because there is no module identity to mint a
/// `TypeRef` against. To resolve local user-type references, lower
/// through [`crate::spec_lower::lower_spec_db`], which threads the module.
pub fn lower_type_expr(ctx: &TypeCtx, expr: &TypeExpr, scope: &TypeParamScope) -> Type {
    lower(ctx, expr, scope, None)
}

/// Lower a single type form against an enclosing module, keeping
/// unresolved local user-type references *nominal* rather than widening
/// them to `any()`.
///
/// This contrasts with the bare [`lower_type_expr`]: that entry point has
/// no module identity, so an unrecognised local type call (a reference to
/// a user `-type` alias) widens to [`TypeCtx::any`] -- which is wrong for
/// any caller that compares types nominally, because an opaque unknown
/// is *not* the top type (`my_type()` is not a supertype of `integer()`).
/// This entry mints a `ctx.user_type(TypeRef::new(module, name, arity),
/// args)` for the unresolved call, so two distinct user-type names stay
/// distinct (incomparable) and the same name stays reflexively equal.
/// The one exception is a call naming more arguments than a `TypeRef`'s
/// `u8` arity can hold (256 or more): it has no representable reference
/// and widens to `any()` like any other unresolvable shape.
///
/// No type bodies are registered, so the minted `user_type` reference
/// stays opaque (its body is never unfolded); a caller that wants alias
/// resolution registers bodies in the `ctx` before lowering.
pub fn lower_type_expr_in_module(
    ctx: &TypeCtx,
    expr: &TypeExpr,
    scope: &TypeParamScope,
    module: &ModuleRef,
) -> Type {
    // Empty local/opaque sets: no declaration shadows a builtin and none is
    // opaque. An unrecognised local call falls through to the final
    // `lower_local_call` branch, which mints a nominal `user_type` ref into
    // `module` rather than widening to `any()`.
    let local = LocalScope::new(module.clone());
    lower(ctx, expr, scope, Some(&local))
}

/// Module-aware lowering used by [`crate::spec_lower::lower_spec_db`]. An
/// unrecognised local type call resolves to a `user_type` / `opaque`
/// reference into `local`'s module instead of `any()`.
pub(crate) fn lower_type_expr_in(
    ctx: &TypeCtx,
    expr: &TypeExpr,
    scope: &TypeParamScope,
    local: &LocalScope,
) -> Type {
    lower(ctx, expr, scope, Some(local))
}

/// The shared walker. `local` is `Some` during a `lower_spec_db` walk
/// (local user-type references resolve) and `None` for a bare
/// `lower_type_expr` call (they widen to `any()`).
fn lower(
    ctx: &TypeCtx,
    expr: &TypeExpr,
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Type {
    match expr {
        TypeExpr::Var { name, .. } => lower_var(ctx, name, scope),
        TypeExpr::Atom { value, .. } => ctx.atom_lit(value.clone()),
        TypeExpr::Integer { value, .. } => ctx.int_range(IntRange::singleton(i128::from(*value))),
        TypeExpr::Char { value, .. } => ctx.int_range(IntRange::singleton(i128::from(*value))),
        TypeExpr::BigInteger { value, .. } => match bigint_to_i128(value) {
            Some(n) => ctx.int_range(IntRange::singleton(n)),
            // A literal that overflows i128 cannot be a precise singleton
            // range; widen to integer() rather than fabricate a bound.
            None => ctx.integer(),
        },
        TypeExpr::Range { low, high, .. } => lower_range(ctx, low, high),
        TypeExpr::Binary {
            base_size, unit, ..
        } => lower_binary(ctx, base_size, unit),
        TypeExpr::Union { variants, .. } => {
            let members = variants
                .iter()
                .map(|v| lower(ctx, v, scope, local))
                .collect();
            ctx.union(members)
        }
        // Annotated type `Name :: Type`: the annotation is for human
        // readers; the lattice type is the body.
        TypeExpr::Annotated { body, .. } => lower(ctx, body, scope, local),
        TypeExpr::Tuple { elements, .. } => {
            let elems = elements
                .iter()
                .map(|e| lower(ctx, e, scope, local))
                .collect();
            ctx.tuple(elems)
        }
        TypeExpr::Map { entries, .. } => lower_map(ctx, entries, scope, local),
        // A local name may also resolve to a native record.
        TypeExpr::Record { .. } => ctx.any(),
        TypeExpr::List {
            element, list_kind, ..
        } => {
            let elem = lower(ctx, element, scope, local);
            match list_kind {
                ListKind::Proper => ctx.proper_list(elem),
                ListKind::Nonempty => ctx.nonempty_list(elem),
            }
        }
        TypeExpr::Call {
            module, name, args, ..
        } => lower_call(ctx, module.as_ref(), name, args, scope, local),
        TypeExpr::Fun { spec, .. } => lower_fun(ctx, spec, scope, local),
    }
}

/// A type variable. `_` lowers to `any()`; a named variable resolves to
/// its bound [`crate::ParamId`] if in scope, else `any()` (a stray
/// variable in a type body is malformed but does not panic the lowerer).
fn lower_var(ctx: &TypeCtx, name: &Atom, scope: &TypeParamScope) -> Type {
    if name.as_str() == "_" {
        return ctx.any();
    }
    match scope.lookup(name) {
        Some(id) => ctx.param(id.0),
        None => ctx.any(),
    }
}

/// An integer range `Lo..Hi`. Both bounds must evaluate to integer
/// literals; otherwise the range is not expressible and widens to
/// `integer()`.
fn lower_range(ctx: &TypeCtx, low: &TypeExpr, high: &TypeExpr) -> Type {
    match (eval_int_literal(low), eval_int_literal(high)) {
        (Some(lo), Some(hi)) => ctx.int_range(IntRange {
            low: IntBound::Value(lo),
            high: IntBound::Value(hi),
        }),
        _ => ctx.integer(),
    }
}

/// A binary type spec `<<_:Base, _:_*Unit>>` -> `Bitstring { unit, base }`.
/// Non-evaluable bounds widen to `bitstring()`.
fn lower_binary(ctx: &TypeCtx, base_size: &TypeExpr, unit: &TypeExpr) -> Type {
    let base = eval_int_literal(base_size).and_then(|v| u32::try_from(v).ok());
    let unit = eval_int_literal(unit).and_then(|v| u32::try_from(v).ok());
    match (base, unit) {
        (Some(b), Some(u)) => ctx.bitstring(u, b),
        _ => ctx.bitstring_any(),
    }
}

/// A function type. `fun()` -> `function_any()`; `fun((...) -> R)` (arity
/// wildcarded) lowers `R` to a `Type` first, then wraps via
/// `function_any_arity(Type)`, preserving the return type per OTP's
/// `erl_types.erl::t_fun(Range) -> ?function(?any, Range)`;
/// a fixed `fun((A, B) -> R)` lowers to a precise `Function([A, B], R)`.
fn lower_fun(
    ctx: &TypeCtx,
    spec: &FunctionTypeShape,
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Type {
    match spec {
        FunctionTypeShape::Any => ctx.function_any(),
        FunctionTypeShape::AnyArity { result } => {
            let range = lower(ctx, result, scope, local);
            ctx.function_any_arity(range)
        }
        FunctionTypeShape::Fixed { args, result } => {
            let domain = args.iter().map(|a| lower(ctx, a, scope, local)).collect();
            let range = lower(ctx, result, scope, local);
            ctx.function(domain, range)
        }
    }
}

/// A map type. Required entries (`:=`) populate `required`; assoc
/// entries (`=>`) are split by key shape:
///
/// - A "broad" key (`any()`, a type variable bound in a `when` clause,
///   or any open-type expression like `atom()` / `integer()`) folds into
///   the `rest` slot. When there are multiple broad entries, the single
///   rest pattern approximates them by unioning the key and value types
///   independently.
/// - A "singleton" key (an atom literal or a single-integer range)
///   populates `optional`, matching the at-most-one-entry-of-this-exact-
///   key semantics.
///
/// An empty entry list is a closed empty map (no rest), matching `#{}`.
fn lower_map(
    ctx: &TypeCtx,
    entries: &[MapTypeEntry],
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Type {
    let mut required: Vec<(Type, Type)> = Vec::new();
    let mut optional: Vec<(Type, Type)> = Vec::new();
    let mut rest_keys: Vec<Type> = Vec::new();
    let mut rest_values: Vec<Type> = Vec::new();

    for entry in entries {
        let key = lower(ctx, &entry.key, scope, local);
        let value = lower(ctx, &entry.value, scope, local);
        match entry.kind {
            MapEntryKind::Exact => required.push((key, value)),
            MapEntryKind::Assoc => {
                if ctx.is_singleton_map_key(key) {
                    optional.push((key, value));
                } else {
                    rest_keys.push(key);
                    rest_values.push(value);
                }
            }
        }
    }

    let rest = if rest_keys.is_empty() {
        None
    } else {
        Some((ctx.union(rest_keys), ctx.union(rest_values)))
    };

    ctx.map_with_shape(MapShape {
        required,
        optional,
        rest,
    })
}

/// A type call `Name(...)` / `Module:Name(...)`.
///
/// `module = Some(M)` is a remote type reference. `module = None` with a
/// recognised built-in name lowers to the built-in lattice type;
/// otherwise it is a local user-type reference, resolved against
/// `local`'s module (a `user_type` / `opaque` atom) when in a
/// `lower_spec_db` walk, or widened to `any()` for a bare
/// `lower_type_expr` call that has no module identity.
fn lower_call(
    ctx: &TypeCtx,
    module: Option<&Atom>,
    name: &Atom,
    args: &[TypeExpr],
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Type {
    if let Some(m) = module {
        return lower_remote_type(ctx, m, name, args, scope, local);
    }
    lower_local_call(ctx, name, args, scope, local)
}

/// A local type call with no module qualifier.
///
/// A recognised built-in lowers to its lattice type. Otherwise it is a
/// reference to a local `-type` / `-opaque` alias: in a `lower_spec_db`
/// walk (`local` is `Some`) it lowers to a `user_type` / `opaque` atom
/// over the enclosing module's `TypeRef`, which the ctx body table
/// resolves; a bare `lower_type_expr` call (`local` is `None`) has no
/// module identity, so it widens to `any()`.
fn lower_local_call(
    ctx: &TypeCtx,
    name: &Atom,
    args: &[TypeExpr],
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Type {
    // A local `-type` / `-opaque` declaration shadows a builtin of the
    // same name/arity (OTP 26+ allows the redefinition with a lint
    // warning; the user body wins). So when this module declares the
    // name/arity, resolve to the registered local body before falling
    // through to the builtin. The common case (no redefinition) finds no
    // registered local ref and falls through to `lower_builtin` unchanged.
    // `TypeRef` stores arity as `u8`, and `erly_syntax::spec::from_forms`
    // refuses wider declarations when building a `SpecDb`. OTP itself does
    // not bound type arity and can compile wider declarations, so a call
    // naming more arguments than that identity can hold is reachable from
    // real modules; it has no representable reference and widens to
    // `any()` like any other unresolvable shape.
    let arity = match u8::try_from(args.len()) {
        Ok(arity) => arity,
        Err(_) => return ctx.any(),
    };
    if let Some(local) = local {
        if let Some(kind) = local.declaration(name, arity) {
            let lowered_args = args
                .iter()
                .map(|a| lower(ctx, a, scope, Some(local)))
                .collect();
            let r = local.type_ref(name, arity);
            return match kind {
                LocalTypeKind::Transparent => ctx.user_type(r, lowered_args),
                LocalTypeKind::Opaque => ctx.opaque(r, lowered_args),
            };
        }
        if let Some(t) = lower_builtin(ctx, name.as_str(), args, scope, Some(local)) {
            return t;
        }
        let lowered_args: Vec<Type> = args
            .iter()
            .map(|a| lower(ctx, a, scope, Some(local)))
            .collect();
        return ctx.user_type(local.type_ref(name, arity), lowered_args);
    }

    if let Some(t) = lower_builtin(ctx, name.as_str(), args, scope, None) {
        return t;
    }
    ctx.any()
}

/// The canonical set of `(name, arity)` pairs that `lower_builtin`
/// recognises. `is_builtin_type` is derived from it, and every
/// `lower_builtin` match arm corresponds to an entry here.
///
pub(crate) const BUILTIN_TYPES: &[(&str, usize)] = &[
    // Universals.
    ("any", 0),
    ("term", 0),
    ("none", 0),
    ("no_return", 0),
    ("dynamic", 0),
    // Atoms.
    ("atom", 0),
    ("module", 0),
    ("node", 0),
    ("boolean", 0),
    ("bool", 0),
    // Numerics.
    ("integer", 0),
    ("non_neg_integer", 0),
    ("pos_integer", 0),
    ("neg_integer", 0),
    ("char", 0),
    ("byte", 0),
    ("arity", 0),
    ("float", 0),
    ("number", 0),
    // Bitstrings.
    ("binary", 0),
    ("nonempty_binary", 0),
    ("bitstring", 0),
    ("nonempty_bitstring", 0),
    // Lists.
    ("nil", 0),
    ("string", 0),
    ("nonempty_string", 0),
    ("list", 0),
    ("list", 1),
    ("nonempty_list", 0),
    ("nonempty_list", 1),
    ("maybe_improper_list", 0),
    ("maybe_improper_list", 2),
    ("nonempty_improper_list", 2),
    ("nonempty_maybe_improper_list", 0),
    ("nonempty_maybe_improper_list", 2),
    // Tuples.
    ("tuple", 0),
    ("record", 0),
    // Functions.
    ("function", 0),
    // Identifiers.
    ("pid", 0),
    ("port", 0),
    ("reference", 0),
    ("identifier", 0),
    // Maps.
    ("map", 0),
    // Compound.
    ("mfa", 0),
    ("timeout", 0),
    // erlang-prelude recursive aliases.
    ("iolist", 0),
    ("iodata", 0),
];

/// Return `true` when `name`/`arity` names a known built-in type.
///
/// Used by `spec_db` to detect predefined-builtin self-ref markers:
/// `-type atom() :: atom().` is a marker (builtin name, self-ref body),
/// not a real local redefinition.
///
/// Derived from [`BUILTIN_TYPES`], which is the single source of truth for
/// the builtin-type set. Add new built-ins there; this predicate follows.
pub(crate) fn is_builtin_type(name: &str, arity: usize) -> bool {
    BUILTIN_TYPES.contains(&(name, arity))
}

/// Resolve a built-in type name at the given arity. Returns `None` when
/// the name is not a known built-in (the caller decides whether that is
/// a user type or a fall-through to `any()`).
///
/// Every arm here corresponds to an entry in [`BUILTIN_TYPES`].
fn lower_builtin(
    ctx: &TypeCtx,
    name: &str,
    args: &[TypeExpr],
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Option<Type> {
    let arity = args.len();
    let lower_arg = |i: usize| lower(ctx, &args[i], scope, local);
    let t = match (name, arity) {
        // Universals.
        ("any", 0) | ("term", 0) => ctx.any(),
        ("none", 0) | ("no_return", 0) => ctx.none(),
        // `dynamic()` erases to its bound (`any()`); provenance, if a
        // caller wants it, is recovered at the SpecDb layer.
        ("dynamic", 0) => ctx.any(),

        // Atoms.
        ("atom", 0) | ("module", 0) | ("node", 0) => ctx.atom_any(),
        ("boolean", 0) | ("bool", 0) => ctx.boolean(),

        // Numerics.
        ("integer", 0) => ctx.integer(),
        ("non_neg_integer", 0) => ctx.non_neg_integer(),
        ("pos_integer", 0) => ctx.pos_integer(),
        ("neg_integer", 0) => ctx.int_range(IntRange {
            low: IntBound::NegInf,
            high: IntBound::Value(-1),
        }),
        ("char", 0) => ctx.int_range(IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(UNICODE_MAX),
        }),
        ("byte", 0) => ctx.int_range(IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(255),
        }),
        ("arity", 0) => ctx.int_range(IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(255),
        }),
        ("float", 0) => ctx.float(),
        ("number", 0) => ctx.number(),

        // Bitstrings.
        ("binary", 0) => ctx.binary(),
        ("nonempty_binary", 0) => ctx.nonempty_binary(),
        ("bitstring", 0) => ctx.bitstring_any(),
        ("nonempty_bitstring", 0) => ctx.nonempty_bitstring(),

        // Lists.
        ("nil", 0) => ctx.empty_list(),
        ("string", 0) => ctx.proper_list(ctx.int_range(IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(UNICODE_MAX),
        })),
        ("nonempty_string", 0) => ctx.nonempty_list(ctx.int_range(IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(UNICODE_MAX),
        })),
        ("list", 0) => ctx.proper_list(ctx.any()),
        ("list", 1) => ctx.proper_list(lower_arg(0)),
        ("nonempty_list", 0) => ctx.nonempty_list(ctx.any()),
        ("nonempty_list", 1) => ctx.nonempty_list(lower_arg(0)),
        ("maybe_improper_list", 0) => {
            let cons = ctx.cons(ctx.any(), ctx.any());
            ctx.union(vec![ctx.empty_list(), cons])
        }
        ("maybe_improper_list", 2) => {
            // OTP `t_maybe_improper_list(Content, Termination)` =
            // `?list(Content, Termination, ?unknown_qual)`:
            // zero-or-more `Content` elements terminated by `Termination`
            // exactly (erl_types.erl). The spine is the fixpoint
            // `mu X. Termination | Cons(Content, X)`; the empty list
            // joins only through `Termination`.
            ctx.maybe_improper_list(lower_arg(0), lower_arg(1))
        }
        ("nonempty_improper_list", 2) => {
            // OTP `from_form` lowers this to `t_cons(Cont, Term)`, i.e.
            // `?nonempty_list(Cont, Term)`: one-or-more `Cont` elements
            // with the spine terminated EXACTLY by `Term` (never nil).
            ctx.improper_list(lower_arg(0), lower_arg(1))
        }
        ("nonempty_maybe_improper_list", 0) => ctx.cons(ctx.any(), ctx.any()),
        ("nonempty_maybe_improper_list", 2) => {
            // OTP `from_form` lowers this to the same `t_cons(Cont, Term)`
            // as `nonempty_improper_list/2`: one-or-more `Content`
            // elements terminated by `Termination` exactly.
            ctx.nonempty_maybe_improper_list(lower_arg(0), lower_arg(1))
        }

        // Tuples.
        ("tuple", 0) => ctx.tuple_any(),
        ("record", 0) => ctx.any(),

        // Functions.
        ("function", 0) => ctx.function_any(),

        // Identifiers.
        ("pid", 0) => ctx.pid(),
        ("port", 0) => ctx.port(),
        ("reference", 0) => ctx.reference(),
        ("identifier", 0) => ctx.union(vec![ctx.pid(), ctx.port(), ctx.reference()]),

        // `map()` / `map/0`: any map. An any-arity open map.
        ("map", 0) => ctx.map_any(),

        // Compound BIFs we expand to lattice shapes.
        ("mfa", 0) => ctx.tuple(vec![
            ctx.atom_any(),
            ctx.atom_any(),
            ctx.int_range(IntRange {
                low: IntBound::Value(0),
                high: IntBound::Value(255),
            }),
        ]),
        ("timeout", 0) => {
            let inf = ctx.atom_lit(Atom::known("infinity"));
            ctx.union(vec![inf, ctx.non_neg_integer()])
        }

        // `iolist` / `iodata`: recursive aliases in the `erlang` prelude.
        // Emit a user-type reference into the `erlang` module so a
        // caller that registers the prelude bodies resolves them
        // transparently; without a registered body the lattice treats
        // the reference as opaque (safe).
        ("iolist", 0) => ctx.user_type(erlang_type_ref("iolist", 0), Vec::new()),
        ("iodata", 0) => ctx.user_type(erlang_type_ref("iodata", 0), Vec::new()),

        // Not a recognised built-in at this arity.
        _ => return None,
    };
    Some(t)
}

/// A remote type reference `Module:Name(Args)` -> a `user_type` atom over
/// the foreign `TypeRef`. The lattice treats it opaquely until a body is
/// registered for that ref (which only happens for the foreign module's
/// own `-type` declarations).
fn lower_remote_type(
    ctx: &TypeCtx,
    module: &Atom,
    name: &Atom,
    args: &[TypeExpr],
    scope: &TypeParamScope,
    local: Option<&LocalScope>,
) -> Type {
    // Same checked conversion as `lower_local_call`: a call wider than
    // the `u8` `TypeRef` arity has no representable reference and widens
    // to `any()` before any argument is lowered.
    let arity = match u8::try_from(args.len()) {
        Ok(arity) => arity,
        Err(_) => return ctx.any(),
    };
    let lowered_args: Vec<Type> = args.iter().map(|a| lower(ctx, a, scope, local)).collect();
    let module_ref = ModuleRef::from_atom(module);
    // A qualified call naming the enclosing module denotes the same
    // declaration as the unqualified spelling, so it keeps the local
    // declaration's kind: an in-module `-opaque` lowers to an opaque
    // atom (what `lower_local_call` emits) rather than a transparent
    // `user_type` reference.
    if let Some(local) = local
        && local.module == module_ref
        && let Some(kind) = local.declaration(name, arity)
    {
        let r = local.type_ref(name, arity);
        return match kind {
            LocalTypeKind::Transparent => ctx.user_type(r, lowered_args),
            LocalTypeKind::Opaque => ctx.opaque(r, lowered_args),
        };
    }
    let r = TypeRef::new(module_ref, name.clone(), arity);
    ctx.user_type(r, lowered_args)
}

/// Best-effort integer literal evaluator for range / binary bounds.
/// Handles plain integer / char / big-integer literals; non-literals
/// (variables, calls) return `None`.
fn eval_int_literal(expr: &TypeExpr) -> Option<i128> {
    match expr {
        TypeExpr::Integer { value, .. } => Some(i128::from(*value)),
        TypeExpr::Char { value, .. } => Some(i128::from(*value)),
        TypeExpr::BigInteger { value, .. } => bigint_to_i128(value),
        _ => None,
    }
}

/// Convert a [`BigInt`] (sign + little-endian base-256 digits) to `i128`,
/// returning `None` on overflow. The signed minimum is admitted: its
/// magnitude `2^127` has no positive `i128` form, but the negative value
/// is exactly `i128::MIN`.
fn bigint_to_i128(b: &BigInt) -> Option<i128> {
    let mut mag: u128 = 0;
    for &digit in b.digits.iter().rev() {
        mag = mag.checked_mul(256)?.checked_add(u128::from(digit))?;
    }
    match b.sign {
        Sign::Positive => i128::try_from(mag).ok(),
        Sign::Negative if mag == 1u128 << 127 => Some(i128::MIN),
        Sign::Negative => i128::try_from(mag).ok().map(|v| -v),
    }
}

/// A `TypeRef` in the `erlang` prelude module.
fn erlang_type_ref(name: &str, arity: u8) -> TypeRef {
    TypeRef::new(
        ModuleRef::Erlang(Atom::known("erlang")),
        Atom::known(name),
        arity,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{is_empty, is_subtype};
    use erly_syntax::erl_ast::Anno;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    use crate::spec_lower::lower_type_expr;

    // ---- TypeExpr construction helpers ------------------------------

    /// A built-in / local / remote type call.
    fn call(module: Option<&str>, name: &str, args: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr::Call {
            module: module.map(Atom::known),
            name: Atom::known(name),
            args,
            anno: Anno::default(),
        }
    }

    /// `Name()` -- a zero-arg type call (the common built-in shape).
    fn builtin(name: &str) -> TypeExpr {
        call(None, name, Vec::new())
    }

    fn var(name: &str) -> TypeExpr {
        TypeExpr::Var {
            name: Atom::known(name),
            anno: Anno::default(),
        }
    }

    fn int_lit(value: i64) -> TypeExpr {
        TypeExpr::Integer {
            value,
            anno: Anno::default(),
        }
    }

    fn atom_lit(value: &str) -> TypeExpr {
        TypeExpr::Atom {
            value: Atom::known(value),
            anno: Anno::default(),
        }
    }

    fn empty_scope() -> TypeParamScope {
        TypeParamScope::new()
    }

    // Mutual-subtype is set equality in the lattice.
    fn same(ctx: &TypeCtx, a: Type, b: Type) -> bool {
        is_subtype(ctx, a, b) && is_subtype(ctx, b, a)
    }

    fn module_ref(kind: u8) -> ModuleRef {
        match kind % 3 {
            0 => ModuleRef::erlang("sample_module"),
            1 => ModuleRef::elixir(&["Sample", "Nested", "Module"]),
            _ => ModuleRef::gleam(&["sample", "nested", "module"]),
        }
    }

    proptest! {
        #[test]
        fn borrowed_local_lookup_matches_full_type_ref_membership(
            local_kind in 0_u8..3,
            declarations in prop::collection::vec(
                (0_u8..3, "[a-z][a-z0-9_]{0,15}", any::<u8>(), any::<bool>()),
                0..80,
            ),
            query_name in "[a-z][a-z0-9_]{0,15}",
            query_arity in any::<u8>(),
        ) {
            let module = module_ref(local_kind);
            let mut old_locals = BTreeSet::new();
            let mut old_opaques = BTreeSet::new();
            for (module_kind, name, arity, opaque) in declarations {
                let type_ref =
                    TypeRef::new(module_ref(module_kind), Atom::known(&name), arity);
                old_locals.insert(type_ref.clone());
                if opaque {
                    old_opaques.insert(type_ref);
                }
            }

            let mut local = LocalScope::new(module.clone());
            for type_ref in &old_locals {
                local.declare(type_ref, old_opaques.contains(type_ref));
            }

            let query_name = Atom::known(&query_name);
            let query_ref = TypeRef::new(module, query_name.clone(), query_arity);
            let expected = if old_locals.contains(&query_ref) {
                Some(if old_opaques.contains(&query_ref) {
                    LocalTypeKind::Opaque
                } else {
                    LocalTypeKind::Transparent
                })
            } else {
                None
            };
            prop_assert_eq!(local.declaration(&query_name, query_arity), expected);
        }
    }

    // ---- Builtins ---------------------------------------------------

    #[test]
    fn builtins_lower_to_their_lattice_constructors() {
        let ctx = TypeCtx::new();
        let s = empty_scope();
        let cases: Vec<(&str, Type)> = vec![
            ("any", ctx.any()),
            ("term", ctx.any()),
            ("none", ctx.none()),
            ("no_return", ctx.none()),
            ("atom", ctx.atom_any()),
            ("boolean", ctx.boolean()),
            ("integer", ctx.integer()),
            ("non_neg_integer", ctx.non_neg_integer()),
            ("pos_integer", ctx.pos_integer()),
            ("float", ctx.float()),
            ("number", ctx.number()),
            ("binary", ctx.binary()),
            ("bitstring", ctx.bitstring_any()),
            ("pid", ctx.pid()),
            ("port", ctx.port()),
            ("reference", ctx.reference()),
            ("nil", ctx.empty_list()),
            ("map", ctx.map_any()),
            ("tuple", ctx.tuple_any()),
            ("function", ctx.function_any()),
            ("record", ctx.any()),
        ];
        for (name, expected) in cases {
            let got = lower_type_expr(&ctx, &builtin(name), &s);
            assert!(
                same(&ctx, got, expected),
                "builtin `{name}` lowered to the wrong lattice type"
            );
        }
    }

    #[test]
    fn module_aware_builtins_stay_builtin_for_every_language_identity() {
        for module in [module_ref(0), module_ref(1), module_ref(2)] {
            let ctx = TypeCtx::new();
            let got = lower_type_expr_in_module(&ctx, &builtin("integer"), &empty_scope(), &module);
            assert!(
                same(&ctx, got, ctx.integer()),
                "{module:?} must not turn integer() into a nominal local type"
            );
        }
    }

    #[test]
    fn dynamic_erases_to_any() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(&ctx, &builtin("dynamic"), &empty_scope());
        assert!(same(&ctx, got, ctx.any()));
    }

    #[test]
    fn char_byte_arity_have_expected_ranges() {
        let ctx = TypeCtx::new();
        let s = empty_scope();
        let char_t = lower_type_expr(&ctx, &builtin("char"), &s);
        let byte_t = lower_type_expr(&ctx, &builtin("byte"), &s);
        // byte() is a subtype of char() (0..255 within 0..0x10FFFF), and
        // both are subtypes of non_neg_integer().
        assert!(is_subtype(&ctx, byte_t, char_t));
        assert!(is_subtype(&ctx, char_t, ctx.non_neg_integer()));
        assert!(!is_subtype(&ctx, char_t, byte_t));

        // arity() is OTP's 0..255: the same interval as byte() here and
        // within non_neg_integer().
        let arity_t = lower_type_expr(&ctx, &builtin("arity"), &s);
        assert!(same(&ctx, arity_t, byte_t));
        assert!(is_subtype(&ctx, arity_t, ctx.non_neg_integer()));
    }

    #[test]
    fn nonempty_binary_is_distinct_from_binary_and_excludes_empty() {
        let ctx = TypeCtx::new();
        let s = empty_scope();
        let bin = lower_type_expr(&ctx, &builtin("binary"), &s);
        let nonempty = lower_type_expr(&ctx, &builtin("nonempty_binary"), &s);
        let empty = ctx.bitstring(0, 0);
        assert_ne!(bin, nonempty, "nonempty_binary() must differ from binary()");
        assert!(is_subtype(&ctx, empty, bin), "<<>> is a binary()");
        assert!(
            !is_subtype(&ctx, empty, nonempty),
            "<<>> is not a nonempty_binary()"
        );
    }

    // ---- Literals ---------------------------------------------------

    #[test]
    fn integer_literal_is_singleton_range() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(&ctx, &int_lit(42), &empty_scope());
        let expected = ctx.int_range(IntRange::singleton(42));
        assert!(same(&ctx, got, expected));
        // 42 is a subtype of integer(); 43 is not a subtype of {42}.
        assert!(is_subtype(&ctx, got, ctx.integer()));
        let forty_three = ctx.int_range(IntRange::singleton(43));
        assert!(!is_subtype(&ctx, forty_three, got));
    }

    #[test]
    fn negative_big_integer_literal_lowers_within_i128() {
        let ctx = TypeCtx::new();
        // BigInteger carrying -300 (LE digits [44, 1] = 300, negative).
        let big = TypeExpr::BigInteger {
            value: BigInt {
                sign: Sign::Negative,
                digits: vec![44, 1],
            },
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &big, &empty_scope());
        let expected = ctx.int_range(IntRange::singleton(-300));
        assert!(same(&ctx, got, expected));
    }

    #[test]
    fn signed_minimum_big_integer_literal_lowers_precisely() {
        let ctx = TypeCtx::new();
        // -2^127, the representable i128 minimum: its magnitude 2^127
        // (LE digits 15 zeros then 0x80) has no positive i128 form, but
        // the negative value is exactly `i128::MIN`, so the literal must
        // lower to the singleton range rather than widen to integer().
        let mut digits = vec![0u8; 15];
        digits.push(0x80);
        let min = TypeExpr::BigInteger {
            value: BigInt {
                sign: Sign::Negative,
                digits,
            },
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &min, &empty_scope());
        let expected = ctx.int_range(IntRange::singleton(i128::MIN));
        assert!(same(&ctx, got, expected));
    }

    #[test]
    fn atom_literal_lowers_to_singleton_atom() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(&ctx, &atom_lit("ok"), &empty_scope());
        let expected = ctx.atom_lit(Atom::known("ok"));
        assert!(same(&ctx, got, expected));
        assert!(is_subtype(&ctx, got, ctx.atom_any()));
        let other = ctx.atom_lit(Atom::known("error"));
        assert!(!is_subtype(&ctx, other, got));
    }

    // ---- Unions, ranges --------------------------------------------

    #[test]
    fn union_lowers_to_lattice_union() {
        let ctx = TypeCtx::new();
        let u = TypeExpr::Union {
            variants: vec![atom_lit("ok"), int_lit(1)],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &u, &empty_scope());
        let expected = ctx.union(vec![
            ctx.atom_lit(Atom::known("ok")),
            ctx.int_range(IntRange::singleton(1)),
        ]);
        assert!(same(&ctx, got, expected));
        assert!(is_subtype(&ctx, ctx.atom_lit(Atom::known("ok")), got));
        assert!(is_subtype(&ctx, ctx.int_range(IntRange::singleton(1)), got));
    }

    #[test]
    fn empty_union_lowers_to_none() {
        let ctx = TypeCtx::new();
        let u = TypeExpr::Union {
            variants: vec![],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &u, &empty_scope());
        assert!(same(&ctx, got, ctx.none()));
    }

    #[test]
    fn range_lowers_to_int_range() {
        let ctx = TypeCtx::new();
        let r = TypeExpr::Range {
            low: Box::new(int_lit(1)),
            high: Box::new(int_lit(10)),
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &r, &empty_scope());
        let expected = ctx.int_range(IntRange {
            low: IntBound::Value(1),
            high: IntBound::Value(10),
        });
        assert!(same(&ctx, got, expected));
        assert!(is_subtype(&ctx, ctx.int_range(IntRange::singleton(5)), got));
        assert!(!is_subtype(
            &ctx,
            ctx.int_range(IntRange::singleton(11)),
            got
        ));
    }

    // ---- Lists ------------------------------------------------------

    #[test]
    fn list_kinds_lower_to_proper_and_nonempty() {
        let ctx = TypeCtx::new();
        let proper = TypeExpr::List {
            element: Box::new(builtin("integer")),
            list_kind: ListKind::Proper,
            anno: Anno::default(),
        };
        let nonempty = TypeExpr::List {
            element: Box::new(builtin("integer")),
            list_kind: ListKind::Nonempty,
            anno: Anno::default(),
        };
        let proper_t = lower_type_expr(&ctx, &proper, &empty_scope());
        let nonempty_t = lower_type_expr(&ctx, &nonempty, &empty_scope());
        assert!(same(&ctx, proper_t, ctx.proper_list(ctx.integer())));
        // [] is a proper list but not a nonempty one.
        assert!(is_subtype(&ctx, ctx.empty_list(), proper_t));
        assert!(!is_subtype(&ctx, ctx.empty_list(), nonempty_t));
        // nonempty <: proper.
        assert!(is_subtype(&ctx, nonempty_t, proper_t));
    }

    // ---- Improper lists (OTP `?list(Content, Termination, Size)`) ----
    //
    // OTP models every spine element uniformly with a single termination
    // (erl_types.erl ~line 344, t_cons ~line 1032). A faithful lowering
    // must therefore admit multi-element improper lists `[H, H | T]` and,
    // for the nonempty *improper* variant, exclude nil-terminated lists.

    /// `[1, 2 | atom]` -- a two-cell improper list terminated by an atom.
    fn cons_1_2_atom(ctx: &TypeCtx) -> Type {
        let one = ctx.int_range(IntRange::singleton(1));
        let two = ctx.int_range(IntRange::singleton(2));
        let tail = ctx.cons(two, ctx.atom_lit(Atom::known("undefined")));
        ctx.cons(one, tail)
    }

    /// `[1 | atom]` -- a single-cell improper list terminated by an atom.
    fn cons_1_atom(ctx: &TypeCtx) -> Type {
        let one = ctx.int_range(IntRange::singleton(1));
        ctx.cons(one, ctx.atom_lit(Atom::known("undefined")))
    }

    /// `[1]` -- a proper, nil-terminated single-element list.
    fn proper_one(ctx: &TypeCtx) -> Type {
        let one = ctx.int_range(IntRange::singleton(1));
        ctx.cons(one, ctx.empty_list())
    }

    fn improper_call(name: &str) -> TypeExpr {
        call(None, name, vec![builtin("integer"), builtin("atom")])
    }

    /// Terminator `atom() | nil`: a `nil`-admitting termination, so the
    /// empty list joins through the terminator itself, never through an
    /// injected spine case.
    fn nil_admitting_call(name: &str) -> TypeExpr {
        let term = TypeExpr::Union {
            variants: vec![builtin("atom"), builtin("nil")],
            anno: Anno::default(),
        };
        call(None, name, vec![builtin("integer"), term])
    }

    #[test]
    fn maybe_improper_list_admits_multi_element_improper() {
        // OTP `?list(Content, Termination, ?unknown_qual)` forwards the
        // terminator exactly (`erl_types.erl::t_maybe_improper_list/2`).
        let ctx = TypeCtx::new();
        let ty = lower_type_expr(&ctx, &improper_call("maybe_improper_list"), &empty_scope());
        // The list may have multiple cells before the terminator.
        assert!(
            is_subtype(&ctx, cons_1_2_atom(&ctx), ty),
            "[1,2|atom] is a maybe_improper_list(integer(), atom())"
        );
        // Single improper still admitted.
        assert!(is_subtype(&ctx, cons_1_atom(&ctx), ty));
        // The bare terminator itself is NOT a member (OTP 29.1.2:
        // `t_inf(maybe_improper_list(integer(), atom()), atom())` is
        // `none`; the terminator only ends spines).
        assert!(!is_subtype(
            &ctx,
            ctx.atom_lit(Atom::known("undefined")),
            ty
        ));
        // `atom()` does not admit nil, so no proper list is a member:
        // neither [] nor [1] terminates in a value of atom().
        assert!(!is_subtype(&ctx, ctx.empty_list(), ty));
        assert!(!is_subtype(&ctx, proper_one(&ctx), ty));
    }

    #[test]
    fn maybe_improper_list_admits_proper_lists_through_a_nil_admitting_terminator() {
        let ctx = TypeCtx::new();
        let ty = lower_type_expr(
            &ctx,
            &nil_admitting_call("maybe_improper_list"),
            &empty_scope(),
        );
        // nil is in the terminator, so [] and nil-terminated lists join
        // through the terminator type.
        assert!(is_subtype(&ctx, ctx.empty_list(), ty));
        assert!(is_subtype(&ctx, proper_one(&ctx), ty));
        assert!(is_subtype(&ctx, cons_1_atom(&ctx), ty));
    }

    #[test]
    fn nonempty_maybe_improper_list_admits_multi_element_improper() {
        let ctx = TypeCtx::new();
        let ty = lower_type_expr(
            &ctx,
            &improper_call("nonempty_maybe_improper_list"),
            &empty_scope(),
        );
        // The list may have multiple cells before the terminator.
        assert!(
            is_subtype(&ctx, cons_1_2_atom(&ctx), ty),
            "[1,2|atom] is a nonempty_maybe_improper_list(integer(), atom())"
        );
        assert!(is_subtype(&ctx, cons_1_atom(&ctx), ty));
        // Nonempty, and the `atom()` terminator excludes nil: [] and the
        // nil-terminated [1] are outside.
        assert!(!is_subtype(&ctx, ctx.empty_list(), ty));
        assert!(!is_subtype(&ctx, proper_one(&ctx), ty));
    }

    #[test]
    fn nonempty_maybe_improper_list_admits_nil_terminated_spines_through_the_terminator() {
        let ctx = TypeCtx::new();
        let ty = lower_type_expr(
            &ctx,
            &nil_admitting_call("nonempty_maybe_improper_list"),
            &empty_scope(),
        );
        // [1] is one element terminated by nil, a member of the
        // terminator type; [] stays excluded by the nonempty qualifier.
        assert!(is_subtype(&ctx, proper_one(&ctx), ty));
        assert!(!is_subtype(&ctx, ctx.empty_list(), ty));
    }

    #[test]
    fn nonempty_improper_list_excludes_proper_lists() {
        let ctx = TypeCtx::new();
        let ty = lower_type_expr(
            &ctx,
            &improper_call("nonempty_improper_list"),
            &empty_scope(),
        );
        // An atom terminator excludes the proper list [1].
        assert!(
            !is_subtype(&ctx, proper_one(&ctx), ty),
            "[1] is NOT a nonempty_improper_list(integer(), atom())"
        );
        assert!(!is_subtype(&ctx, ctx.empty_list(), ty));
        // Improper lists, single and multi-cell, are admitted.
        assert!(is_subtype(&ctx, cons_1_atom(&ctx), ty));
        assert!(
            is_subtype(&ctx, cons_1_2_atom(&ctx), ty),
            "[1,2|atom] is a nonempty_improper_list(integer(), atom())"
        );
    }

    #[test]
    fn bare_nil_call_lowers_to_empty_list() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(&ctx, &builtin("nil"), &empty_scope());
        assert!(same(&ctx, got, ctx.empty_list()));
    }

    // ---- Tuples -----------------------------------------------------

    #[test]
    fn fixed_tuple_lowers_with_element_types() {
        let ctx = TypeCtx::new();
        let t = TypeExpr::Tuple {
            elements: vec![atom_lit("ok"), builtin("integer")],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &t, &empty_scope());
        let expected = ctx.tuple(vec![ctx.atom_lit(Atom::known("ok")), ctx.integer()]);
        assert!(same(&ctx, got, expected));
        // A fixed tuple is a subtype of tuple().
        assert!(is_subtype(&ctx, got, ctx.tuple_any()));
    }

    #[test]
    fn tuple_any_admits_fixed_tuples() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(&ctx, &builtin("tuple"), &empty_scope());
        let fixed = ctx.tuple(vec![ctx.integer()]);
        assert!(same(&ctx, got, ctx.tuple_any()));
        assert!(is_subtype(&ctx, fixed, got));
    }

    // ---- Maps -------------------------------------------------------

    #[test]
    fn empty_map_lowers_to_closed_empty_map() {
        let ctx = TypeCtx::new();
        let m = TypeExpr::Map {
            entries: vec![],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &m, &empty_scope());
        let expected = ctx.map_with_shape(MapShape {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        assert!(same(&ctx, got, expected));
    }

    #[test]
    fn map_required_and_optional_entries() {
        let ctx = TypeCtx::new();
        let m = TypeExpr::Map {
            entries: vec![
                MapTypeEntry {
                    kind: MapEntryKind::Exact,
                    key: atom_lit("name"),
                    value: builtin("binary"),
                    anno: Anno::default(),
                },
                MapTypeEntry {
                    kind: MapEntryKind::Assoc,
                    key: atom_lit("age"),
                    value: builtin("integer"),
                    anno: Anno::default(),
                },
            ],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &m, &empty_scope());
        let expected = ctx.map_with_shape(MapShape {
            required: vec![(ctx.atom_lit(Atom::known("name")), ctx.binary())],
            optional: vec![(ctx.atom_lit(Atom::known("age")), ctx.integer())],
            rest: None,
        });
        assert!(same(&ctx, got, expected));
    }

    #[test]
    fn map_assoc_any_key_folds_into_rest() {
        let ctx = TypeCtx::new();
        let m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: builtin("any"),
                value: builtin("any"),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &m, &empty_scope());
        assert!(same(&ctx, got, ctx.map_any()));
    }

    #[test]
    fn map_assoc_atom_keyed_broad_value_folds_into_rest() {
        // `#{atom() => binary()}` -- the key is a broad type, not a
        // singleton, so the entry pattern is universal over atom keys.
        // Should land in the `rest` slot, not `optional`.
        let ctx = TypeCtx::new();
        let m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: builtin("atom"),
                value: builtin("binary"),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &m, &empty_scope());
        let expected = ctx.map_with_shape(MapShape {
            required: vec![],
            optional: vec![],
            rest: Some((ctx.atom_any(), ctx.binary())),
        });
        assert!(same(&ctx, got, expected));
    }

    #[test]
    fn map_assoc_type_var_key_folds_into_rest() {
        // `-spec foo(MapOrIter) -> any() when MapOrIter :: #{Key => Value}.`
        // `Key` and `Value` are universally-quantified type variables; the
        // map's entry pattern is universal over (Key, Value) pairs and
        // belongs in `rest`. The pre-fix bug was misrouting this into
        // `optional`, which means "at most one entry of that type" and
        // contradicts OTP's `#{K => V}` semantics.
        let ctx = TypeCtx::new();
        let mut scope = TypeParamScope::new();
        let key_id = scope.bind(&Atom::known("Key"));
        let val_id = scope.bind(&Atom::known("Value"));
        let m = TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: TypeExpr::Var {
                    name: Atom::known("Key"),
                    anno: Anno::default(),
                },
                value: TypeExpr::Var {
                    name: Atom::known("Value"),
                    anno: Anno::default(),
                },
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &m, &scope);
        let expected = ctx.map_with_shape(MapShape {
            required: vec![],
            optional: vec![],
            rest: Some((ctx.param(key_id.0), ctx.param(val_id.0))),
        });
        assert!(
            same(&ctx, got, expected),
            "got {got:?}, expected {expected:?}"
        );
    }

    // ---- Funs -------------------------------------------------------

    #[test]
    fn fixed_fun_lowers_to_function_domain_range() {
        let ctx = TypeCtx::new();
        let f = TypeExpr::Fun {
            spec: FunctionTypeShape::Fixed {
                args: vec![builtin("integer")],
                result: Box::new(builtin("atom")),
            },
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &f, &empty_scope());
        let expected = ctx.function(vec![ctx.integer()], ctx.atom_any());
        assert!(same(&ctx, got, expected));
        assert!(is_subtype(&ctx, got, ctx.function_any()));
    }

    #[test]
    fn fun_any_lowers_to_function_any() {
        let ctx = TypeCtx::new();
        let any_fun = TypeExpr::Fun {
            spec: FunctionTypeShape::Any,
            anno: Anno::default(),
        };
        assert!(same(
            &ctx,
            lower_type_expr(&ctx, &any_fun, &empty_scope()),
            ctx.function_any()
        ));
    }

    #[test]
    fn any_arity_fun_lowers_to_function_any_arity_preserving_range() {
        // `fun((...) -> integer())` lowers to the FunctionAnyArity variant
        // with the integer range preserved -- matching OTP's
        // `erl_types.erl::t_fun(Range) -> ?function(?any, Range)`. Pins
        // the contract that the wildcard arity does NOT lose the range
        // (which would have collapsed it to `function_any()`).
        let ctx = TypeCtx::new();
        let any_arity = TypeExpr::Fun {
            spec: FunctionTypeShape::AnyArity {
                result: Box::new(builtin("integer")),
            },
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &any_arity, &empty_scope());
        let expected = ctx.function_any_arity(ctx.integer());
        assert!(same(&ctx, got, expected));
        // Subtype of fun() since FunctionAnyArity is narrower than FunctionAny.
        assert!(is_subtype(&ctx, got, ctx.function_any()));
        // The "lost range" case is the inverse: function_any() is NOT a
        // subtype of fun((...) -> integer()).
        assert!(!is_subtype(&ctx, ctx.function_any(), got));
    }

    // ---- Binary -----------------------------------------------------

    #[test]
    fn binary_shape_lowers_to_bitstring_unit_base() {
        let ctx = TypeCtx::new();
        // <<_:16, _:_*8>> -> Bitstring { unit: 8, base: 16 }.
        let b = TypeExpr::Binary {
            base_size: Box::new(int_lit(16)),
            unit: Box::new(int_lit(8)),
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &b, &empty_scope());
        let expected = ctx.bitstring(8, 16);
        assert!(same(&ctx, got, expected));
    }

    // ---- Annotated --------------------------------------------------

    #[test]
    fn annotated_type_discards_annotation_keeps_body() {
        let ctx = TypeCtx::new();
        let a = TypeExpr::Annotated {
            name: Atom::known("X"),
            body: Box::new(builtin("integer")),
            anno: Anno::default(),
        };
        let got = lower_type_expr(&ctx, &a, &empty_scope());
        assert!(same(&ctx, got, ctx.integer()));
    }

    // ---- Type variables --------------------------------------------

    #[test]
    fn bound_var_lowers_to_param_and_substitutes() {
        use crate::{ParamId, substitute_params};
        use std::collections::HashMap;

        let ctx = TypeCtx::new();
        let mut scope = TypeParamScope::new();
        let id = scope.bind(&Atom::known("A"));
        let got = lower_type_expr(&ctx, &var("A"), &scope);
        assert!(
            same(&ctx, got, ctx.param(id.0)),
            "A must lower to its Param"
        );

        // Round-trip through substitute_params: replacing Param(id) with
        // integer() yields integer().
        let subst: HashMap<ParamId, Type> = [(id, ctx.integer())].into_iter().collect();
        let substituted = substitute_params(&ctx, got, &subst);
        assert!(same(&ctx, substituted, ctx.integer()));
    }

    #[test]
    fn underscore_var_lowers_to_any() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(&ctx, &var("_"), &empty_scope());
        assert!(same(&ctx, got, ctx.any()));
    }

    #[test]
    fn unbound_var_lowers_to_any() {
        let ctx = TypeCtx::new();
        // "B" is not bound in the (empty) scope.
        let got = lower_type_expr(&ctx, &var("B"), &empty_scope());
        assert!(same(&ctx, got, ctx.any()));
    }

    // ---- User / remote types ---------------------------------------

    #[test]
    fn bare_local_user_type_widens_to_any_without_module_context() {
        let ctx = TypeCtx::new();
        // A non-builtin local call has no module identity in the bare
        // entry point, so it widens to any().
        let got = lower_type_expr(&ctx, &call(None, "my_alias", Vec::new()), &empty_scope());
        assert!(same(&ctx, got, ctx.any()));
    }

    #[test]
    fn remote_type_lowers_to_user_type_reference() {
        let ctx = TypeCtx::new();
        let got = lower_type_expr(
            &ctx,
            &call(Some("queue"), "queue", vec![builtin("integer")]),
            &empty_scope(),
        );
        let r = TypeRef::new(
            ModuleRef::Erlang(Atom::known("queue")),
            Atom::known("queue"),
            1,
        );
        let expected = ctx.user_type(r, vec![ctx.integer()]);
        // Unresolved (no body registered), so it is its own reference node.
        assert_eq!(got, expected);
    }

    #[test]
    fn in_module_keeps_unresolved_local_user_type_nominal() {
        use crate::spec_lower::lower_type_expr_in_module;
        use crate::{AtomKind, TypeKind, is_subtype};

        let ctx = TypeCtx::new();
        let m = ModuleRef::Erlang(Atom::known("m"));

        // An unresolved local call lowers to a nominal user_type ref into
        // the enclosing module -- NOT any() (the bug this fixes).
        let got =
            lower_type_expr_in_module(&ctx, &call(None, "my_type", Vec::new()), &empty_scope(), &m);
        let expected_ref = TypeRef::new(m.clone(), Atom::known("my_type"), 0);
        let expected = ctx.user_type(expected_ref, Vec::new());
        assert_eq!(got, expected, "unresolved local type must stay nominal");

        // Confirm via the structural view it is a UserType atom, not any().
        match ctx.kind(got) {
            TypeKind::Atom(AtomKind::UserType(r, args)) => {
                assert_eq!(r, TypeRef::new(m.clone(), Atom::known("my_type"), 0));
                assert!(args.is_empty());
            }
            other => panic!("expected UserType atom, got {other:?}"),
        }
        // An opaque unknown is NOT the top type.
        assert!(
            !same(&ctx, got, ctx.any()),
            "user_type must not equal any()"
        );

        // Two distinct user-type names are mutually non-subtype-related
        // (incomparable), so a signature diff cannot fabricate narrow/wide.
        let other = lower_type_expr_in_module(
            &ctx,
            &call(None, "other_type", Vec::new()),
            &empty_scope(),
            &m,
        );
        assert_ne!(
            got, other,
            "distinct user-types must lower to distinct refs"
        );
        assert!(!is_subtype(&ctx, got, other));
        assert!(!is_subtype(&ctx, other, got));

        // A user-type and a builtin are mutually incomparable too.
        let int = ctx.integer();
        assert!(!is_subtype(&ctx, got, int));
        assert!(!is_subtype(&ctx, int, got));
    }

    // ---- Fallback ---------------------------------------------------

    #[test]
    fn unknown_builtin_name_falls_back_to_any() {
        let ctx = TypeCtx::new();
        // A name that is not a recognised builtin and has no module ->
        // any() in the bare path (forward-compat shape, never panics).
        let got = lower_type_expr(
            &ctx,
            &call(None, "some_future_builtin", Vec::new()),
            &empty_scope(),
        );
        assert!(same(&ctx, got, ctx.any()));
        assert!(!is_empty(&ctx, got));
    }

    #[test]
    fn over_wide_type_calls_widen_to_any_before_resolution() {
        // OTP 29.1.2 compiles a /256 type declaration and a 256-argument
        // reference, but `TypeRef` stores arity as `u8` (`erly_syntax`
        // refuses wider declarations when building a `SpecDb`). A call
        // naming 256 arguments therefore has no representable reference:
        // both the local and the remote path widen to `any()` instead of
        // minting a /255 reference that carries 256 arguments.
        use crate::spec_lower::lower_type_expr_in_module;

        let ctx = TypeCtx::new();
        let m = ModuleRef::Erlang(Atom::known("m"));
        let args = || (0..256).map(|_| builtin("any")).collect::<Vec<_>>();

        let local = lower_type_expr_in_module(&ctx, &call(None, "big", args()), &empty_scope(), &m);
        assert!(
            same(&ctx, local, ctx.any()),
            "256-argument local call widens to any()"
        );

        let remote = lower_type_expr_in_module(
            &ctx,
            &call(Some("other"), "big", args()),
            &empty_scope(),
            &m,
        );
        assert!(
            same(&ctx, remote, ctx.any()),
            "256-argument remote call widens to any()"
        );
    }

    // ---- Records ----------------------------------------------------

    #[test]
    fn native_record_types_do_not_narrow_to_tuples() {
        let ctx = TypeCtx::new();
        let native = TypeExpr::Record {
            name: erly_syntax::erl_ast::TypeRecordName::remote(
                Atom::known("m"),
                Atom::known("state"),
            ),
            field_overrides: vec![],
            anno: Anno::default(),
        };
        assert_eq!(lower_type_expr(&ctx, &native, &empty_scope()), ctx.any());
        assert_eq!(
            lower_type_expr(&ctx, &call(None, "record", vec![]), &empty_scope()),
            ctx.any()
        );
    }

    #[test]
    fn local_record_type_lowers_to_any() {
        let ctx = TypeCtx::new();
        let rec = TypeExpr::Record {
            name: erly_syntax::erl_ast::TypeRecordName::local(Atom::known("state")),
            field_overrides: vec![],
            anno: Anno::default(),
        };
        assert_eq!(lower_type_expr(&ctx, &rec, &empty_scope()), ctx.any());
    }

    // ---- BUILTIN_TYPES const pins lower_builtin --------------------------

    /// Every entry in `BUILTIN_TYPES` must fire a `lower_builtin` arm.
    ///
    /// For each `(name, arity)` pair, build `arity` dummy `any()` arg
    /// `TypeExpr`s and assert that `lower_builtin` returns `Some`. Fails if
    /// a const entry has no matching arm (catches entries in BUILTIN_TYPES
    /// that have no arm).
    #[test]
    fn builtin_types_const_covers_lower_builtin() {
        let ctx = TypeCtx::new();
        let scope = empty_scope();
        for &(name, arity) in BUILTIN_TYPES {
            let args: Vec<TypeExpr> = (0..arity)
                .map(|_| TypeExpr::Call {
                    module: None,
                    name: Atom::known("any"),
                    args: vec![],
                    anno: Anno::default(),
                })
                .collect();
            assert!(
                lower_builtin(&ctx, name, &args, &scope, None).is_some(),
                "BUILTIN_TYPES entry ({name:?}, {arity}) has no matching \
                 lower_builtin arm -- add one or remove the const entry"
            );
        }
    }
}
