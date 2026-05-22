//! Total order on `AtomKind`.
//!
//! Bryant canonical form requires every Branch in a BDD to be labelled by
//! an atom strictly greater (in this order) than every atom that appears
//! in either of its children. The order is lexicographic over a
//! discriminant rank followed by structural comparison within the rank.
//! The choice is arbitrary as long as it is total and stable; the same
//! input always produces the same BDD.

use std::cmp::Ordering;

use rizer_symbols::TypeRef;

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

/// Rank base for `Tuple(elems)` entries: rank = `RANK_TUPLE_BASE + arity`.
const RANK_TUPLE_BASE: u32 = 6;
/// Maximum tuple arity reserved a contiguous rank slot.
const MAX_TUPLE_ARITY: u32 = 255;
/// Rank for `TupleAny`; strictly above the highest concrete tuple rank.
const RANK_TUPLE_ANY: u32 = RANK_TUPLE_BASE + MAX_TUPLE_ARITY + 1;
/// Rank for the unified list-kind slot (`EmptyList` / `Cons` /
/// `ProperList`); sub-order is decided in `cmp_within_kind`.
const RANK_LIST: u32 = 1_000_001;
/// Rank for `Map`.
const RANK_MAP: u32 = 1_000_004;
/// Rank base for `Function(domain, _)`; concrete arities offset from
/// this.
const RANK_FUNCTION_BASE: u32 = 1_000_006;
/// Rank for `FunctionAny`; above any concrete function rank.
const RANK_FUNCTION_ANY: u32 = 2_000_000;

const RANK_PID: u32 = RANK_FUNCTION_ANY + 1;
const RANK_PORT: u32 = RANK_FUNCTION_ANY + 2;
const RANK_REFERENCE: u32 = RANK_FUNCTION_ANY + 3;
const RANK_PARAM: u32 = RANK_FUNCTION_ANY + 4;
const RANK_USER_TYPE: u32 = RANK_FUNCTION_ANY + 5;
const RANK_OPAQUE: u32 = RANK_FUNCTION_ANY + 6;

fn kind_rank(a: &AtomKind) -> u32 {
    use AtomKind as A;
    match a {
        A::AtomLit(_) => 0,
        A::AtomAny => 1,
        A::IntRange(_) => 2,
        A::FloatLit(_) => 3,
        A::Float => 4,
        A::Bitstring { .. } => 5,
        A::Tuple(elems) => RANK_TUPLE_BASE + elems.len() as u32,
        A::TupleAny => RANK_TUPLE_ANY,
        // Unified list-kind slot; cmp_within_kind distinguishes variants.
        A::EmptyList | A::Cons(_, _) | A::ProperList(_) => RANK_LIST,
        A::Map(_) => RANK_MAP,
        A::Function(d, _) => RANK_FUNCTION_BASE + d.len() as u32,
        A::FunctionAny => RANK_FUNCTION_ANY,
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

        // List-kind: sub-order is `EmptyList < Cons < ProperList`.
        (A::EmptyList, A::EmptyList) => Ordering::Equal,
        (A::Cons(h1, t1), A::Cons(h2, t2)) => cmp_type(*h1, *h2).then_with(|| cmp_type(*t1, *t2)),
        (A::ProperList(e1), A::ProperList(e2)) => cmp_type(*e1, *e2),
        (A::EmptyList, A::Cons(_, _)) | (A::EmptyList, A::ProperList(_)) => Ordering::Less,
        (A::Cons(_, _), A::EmptyList) | (A::ProperList(_), A::EmptyList) => Ordering::Greater,
        (A::Cons(_, _), A::ProperList(_)) => Ordering::Less,
        (A::ProperList(_), A::Cons(_, _)) => Ordering::Greater,

        (A::Map(m1), A::Map(m2)) => cmp_map_shape(m1, m2),
        (A::Function(d1, r1), A::Function(d2, r2)) => {
            cmp_type_slice(d1, d2).then_with(|| cmp_type(*r1, *r2))
        }
        (A::FunctionAny, A::FunctionAny) => Ordering::Equal,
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

fn cmp_int_bound(a: IntBound, b: IntBound) -> Ordering {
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
