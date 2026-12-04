//! Total order on `AtomKind`.
//!
//! Bryant canonical form requires every Branch in a BDD to be labelled by
//! an atom strictly less (in this order) than every atom that appears
//! in either of its children. The order is lexicographic over a
//! discriminant rank followed by structural comparison within the rank.
//! The choice is arbitrary as long as it is total and stable: compound
//! atoms compare embedded `Type` handles, which are arena indices local
//! to one [`TypeCtx`](crate::ctx::TypeCtx), so the order and the BDD
//! shape it produces are defined relative to that one ctx.

use std::cmp::Ordering;

use erly_symbols::TypeRef;

use crate::ctx::Type;
use crate::kind::{AtomKind, FloatLit, IntBound, IntRange, MapShape};

/// Compare two atoms using the canonical BDD order.
pub fn cmp_atom(a: &AtomKind, b: &AtomKind) -> Ordering {
    let ra = kind_rank(a);
    let rb = kind_rank(b);
    match ra.cmp(&rb) {
        Ordering::Equal => cmp_within_kind(a, b),
        non_eq => non_eq,
    }
}

// Each kind occupies one fixed rank ordinal. Arity is NOT folded into the
// rank: concrete `Tuple` / `Function` arities are distinguished within
// their rank slot by `cmp_within_kind` (via `cmp_type_slice`, which
// orders by length first). Folding arity into the rank arithmetic (an
// earlier scheme) let a high-arity tuple's rank collide with `TupleAny`
// or another kind's slot -- a legal-input panic. Fixed ordinals make the
// rank space non-overlapping by construction; Erlang tuples can carry up
// to 2^24-1 elements, so arity must never participate in the rank.
const RANK_TUPLE: u32 = 6;
const RANK_TUPLE_ANY: u32 = 7;
/// Unified list-kind slot (`EmptyList` / `Cons` / `ProperList`);
/// sub-order is decided in `cmp_within_kind`.
const RANK_LIST: u32 = 8;
const RANK_MAP: u32 = 9;
const RANK_FUNCTION: u32 = 10;
const RANK_FUNCTION_ANY: u32 = 11;
const RANK_FUNCTION_ANY_ARITY: u32 = 12;
const RANK_PID: u32 = 13;
const RANK_PORT: u32 = 14;
const RANK_REFERENCE: u32 = 15;
const RANK_PARAM: u32 = 16;
const RANK_USER_TYPE: u32 = 17;
const RANK_OPAQUE: u32 = 18;

fn kind_rank(a: &AtomKind) -> u32 {
    use AtomKind as A;
    match a {
        A::AtomLit(_) => 0,
        A::AtomAny => 1,
        A::IntRange(_) => 2,
        A::FloatLit(_) => 3,
        A::Float => 4,
        A::Bitstring { .. } => 5,
        A::Tuple(_) => RANK_TUPLE,
        A::TupleAny => RANK_TUPLE_ANY,
        // Unified list-kind slot; cmp_within_kind distinguishes variants.
        A::EmptyList | A::Cons(_, _) | A::ProperList(_) | A::ImproperList(_) => RANK_LIST,
        A::Map(_) => RANK_MAP,
        A::Function(_, _) => RANK_FUNCTION,
        A::FunctionAny => RANK_FUNCTION_ANY,
        A::FunctionAnyArity(_) => RANK_FUNCTION_ANY_ARITY,
        A::Pid => RANK_PID,
        A::Port => RANK_PORT,
        A::Reference => RANK_REFERENCE,
        A::Param(_) => RANK_PARAM,
        A::UserType(_, _) => RANK_USER_TYPE,
        A::Opaque(_, _) => RANK_OPAQUE,
    }
}

fn cmp_within_kind(a: &AtomKind, b: &AtomKind) -> Ordering {
    use AtomKind as A;
    match (a, b) {
        (A::AtomLit(x), A::AtomLit(y)) => x.as_str().cmp(y.as_str()),
        (A::AtomAny, A::AtomAny) => Ordering::Equal,
        (A::IntRange(x), A::IntRange(y)) => cmp_int_range(*x, *y),
        (A::FloatLit(x), A::FloatLit(y)) => cmp_float_lit(x, y),
        (A::Float, A::Float) => Ordering::Equal,
        (A::Bitstring { unit: u1, base: b1 }, A::Bitstring { unit: u2, base: b2 }) => {
            (u1, b1).cmp(&(u2, b2))
        }
        (A::Tuple(xs), A::Tuple(ys)) => cmp_type_slice(xs, ys),
        (A::TupleAny, A::TupleAny) => Ordering::Equal,

        // List-kind sub-order: `EmptyList < Cons < ProperList <
        // ImproperList`.
        (A::EmptyList, A::EmptyList) => Ordering::Equal,
        (A::Cons(h1, t1), A::Cons(h2, t2)) => cmp_type(*h1, *h2).then_with(|| cmp_type(*t1, *t2)),
        (A::ProperList(e1), A::ProperList(e2)) => cmp_type(*e1, *e2),
        (A::ImproperList(a), A::ImproperList(b)) => {
            cmp_type(a.head(), b.head()).then_with(|| cmp_type(a.term(), b.term()))
        }
        (A::EmptyList, A::Cons(_, _) | A::ProperList(_) | A::ImproperList(_)) => Ordering::Less,
        (A::Cons(_, _) | A::ProperList(_) | A::ImproperList(_), A::EmptyList) => Ordering::Greater,
        (A::Cons(_, _), A::ProperList(_) | A::ImproperList(_)) => Ordering::Less,
        (A::ProperList(_) | A::ImproperList(_), A::Cons(_, _)) => Ordering::Greater,
        (A::ProperList(_), A::ImproperList(_)) => Ordering::Less,
        (A::ImproperList(_), A::ProperList(_)) => Ordering::Greater,

        (A::Map(m1), A::Map(m2)) => cmp_map_shape(m1, m2),
        (A::Function(d1, r1), A::Function(d2, r2)) => {
            cmp_type_slice(d1, d2).then_with(|| cmp_type(*r1, *r2))
        }
        (A::FunctionAny, A::FunctionAny) => Ordering::Equal,
        (A::FunctionAnyArity(r1), A::FunctionAnyArity(r2)) => cmp_type(*r1, *r2),
        (A::Pid, A::Pid) => Ordering::Equal,
        (A::Port, A::Port) => Ordering::Equal,
        (A::Reference, A::Reference) => Ordering::Equal,
        (A::Param(p1), A::Param(p2)) => p1.0.cmp(&p2.0),
        (A::UserType(r1, args1), A::UserType(r2, args2)) => {
            cmp_type_ref(r1, r2).then_with(|| cmp_type_slice(args1, args2))
        }
        (A::Opaque(r1, args1), A::Opaque(r2, args2)) => {
            cmp_type_ref(r1, r2).then_with(|| cmp_type_slice(args1, args2))
        }
        // `cmp_atom` already dispatched on `kind_rank`, so this function
        // is only called with `a` and `b` in the same rank slot. Reaching
        // this fallback means a new `AtomKind` variant was added without a
        // matching arm, or the rank table was edited inconsistently --
        // both are local bugs.
        _ => unreachable!(
            "cmp_within_kind hit with mismatched variants in the same rank slot: {a:?} vs {b:?}",
        ),
    }
}

fn cmp_int_range(a: IntRange, b: IntRange) -> Ordering {
    cmp_int_bound(a.low, b.low).then_with(|| cmp_int_bound(a.high, b.high))
}

pub(super) fn cmp_int_bound(a: IntBound, b: IntBound) -> Ordering {
    use IntBound::*;
    match (a, b) {
        (NegInf, NegInf) => Ordering::Equal,
        (NegInf, _) => Ordering::Less,
        (_, NegInf) => Ordering::Greater,
        (PosInf, PosInf) => Ordering::Equal,
        (PosInf, _) => Ordering::Greater,
        (_, PosInf) => Ordering::Less,
        (Value(x), Value(y)) => x.cmp(&y),
    }
}

fn cmp_float_lit(a: &FloatLit, b: &FloatLit) -> Ordering {
    let ax = if a.0.is_nan() {
        f64::NAN.to_bits()
    } else {
        a.0.to_bits()
    };
    let bx = if b.0.is_nan() {
        f64::NAN.to_bits()
    } else {
        b.0.to_bits()
    };
    ax.cmp(&bx)
}

fn cmp_type_slice(xs: &[Type], ys: &[Type]) -> Ordering {
    xs.len().cmp(&ys.len()).then_with(|| {
        for (x, y) in xs.iter().zip(ys.iter()) {
            match cmp_type(*x, *y) {
                Ordering::Equal => continue,
                non_eq => return non_eq,
            }
        }
        Ordering::Equal
    })
}

/// Comparison on [`Type`] uses the arena index. Stable within a ctx
/// (identical types receive identical indices) and total.
pub fn cmp_type(a: Type, b: Type) -> Ordering {
    a.cmp(&b)
}

fn cmp_map_shape(a: &MapShape, b: &MapShape) -> Ordering {
    cmp_type_pair_slice(&a.required, &b.required)
        .then_with(|| cmp_type_pair_slice(&a.optional, &b.optional))
        .then_with(|| match (a.rest.as_ref(), b.rest.as_ref()) {
            (None, None) => Ordering::Equal,
            (None, _) => Ordering::Less,
            (_, None) => Ordering::Greater,
            (Some((k1, v1)), Some((k2, v2))) => cmp_type(*k1, *k2).then_with(|| cmp_type(*v1, *v2)),
        })
}

fn cmp_type_pair_slice(xs: &[(Type, Type)], ys: &[(Type, Type)]) -> Ordering {
    xs.len().cmp(&ys.len()).then_with(|| {
        for ((kx, vx), (ky, vy)) in xs.iter().zip(ys.iter()) {
            match cmp_type(*kx, *ky).then_with(|| cmp_type(*vx, *vy)) {
                Ordering::Equal => continue,
                non_eq => return non_eq,
            }
        }
        Ordering::Equal
    })
}

fn cmp_type_ref(a: &TypeRef, b: &TypeRef) -> Ordering {
    a.cmp(b)
}
