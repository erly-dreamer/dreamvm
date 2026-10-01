//! Compute intersections and unions in a flat, copyable type lattice.
//!
//! [`Type`] describes a BEAM value category with optional integer bounds,
//! atom index, or arity. [`meet`] intersects descriptors and [`join`] widens
//! them to the smallest descriptor this lattice can express.
//!
//! # Example
//!
//! ```
//! use dreamvm_types::{Type, join, meet};
//!
//! let a = Type::Integer { min: 0, max: 10 };
//! let b = Type::Integer { min: 5, max: 20 };
//! assert_eq!(meet(&a, &b), Type::Integer { min: 5, max: 10 });
//! assert_eq!(join(&a, &b), Type::Integer { min: 0, max: 20 });
//! ```
//!
//! # Lattice rules
//!
//! [`Type::Any`] is the top descriptor and [`Type::None`] is the empty
//! descriptor. `meet(Any, X) = X`; `meet(None, X) = None`;
//! `join(None, X) = X`; `join(Any, X) = Any`.
//!
//! Integer intervals retain bounds. Atom, tuple, and function descriptors
//! retain a specific constraint when compatible. Joining incompatible value
//! categories widens to [`Type::Any`]; intersecting them yields [`Type::None`].
//!
//! # Boundaries
//!
//! This crate computes only on descriptors. It does not inspect runtime
//! values, own canonical identities, generate guards, or execute code. It has
//! no active runtime consumer. Richer static type analysis belongs to
//! `erly-types`; runtime representation belongs to `dreamvm-term`.
//!
//! The lattice is intentionally flat and cannot represent arbitrary unions.
//! All operations are pure computation without I/O or VM-owned mutable state.

#![forbid(unsafe_code)]

// ---------------------------------------------------------------------------
// Type
// ---------------------------------------------------------------------------

/// A flat, `Copy` descriptor of a BEAM value category.
///
/// Each variant describes one shape in the BEAM value universe. Descriptors
/// can be stored directly without boxing or retaining runtime ownership.
///
/// The lattice is flat: it does not represent arbitrary union types. When
/// narrowing cannot stay within one concrete category, a descriptor widens to
/// [`Type::Any`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    /// Top of the lattice. Every BEAM value satisfies `Any`.
    Any,
    /// Bottom of the lattice. No BEAM value satisfies `None`.
    None,
    /// An integer in the range `[min, max]` (both inclusive).
    ///
    /// `i64::MIN` / `i64::MAX` represent the open ends for values that
    /// fit in `i64`. [`Type::BigInt`] describes integers outside this range.
    Integer {
        /// Inclusive lower bound.
        min: i64,
        /// Inclusive upper bound.
        max: i64,
    },
    /// A bignum integer outside the `i64` range, without interval constraints.
    BigInt,
    /// An IEEE 754 double.
    Float,
    /// An atom, with an optional process-wide registry index.
    ///
    /// `Atom { specific: None }` means "any atom".
    /// `Atom { specific: Some(idx) }` means exactly the immediate atom at that
    /// append-only registry index.
    Atom {
        /// `Some(registry_index)` for a specific atom; `None` for any atom.
        specific: Option<u32>,
    },
    /// A tuple. `arity` is known when `Some`.
    Tuple {
        /// `Some(n)` for a known-arity tuple; `None` for any tuple.
        arity: Option<u32>,
    },
    /// A list (cons cell or the empty list `[]`).
    List,
    /// A map.
    Map,
    /// A binary (byte string).
    Binary,
    /// A process identifier.
    Pid,
    /// An Erlang reference.
    Reference,
    /// A port identifier.
    Port,
    /// A function (fun term / closure). `arity` is known when `Some`.
    Fun {
        /// `Some(n)` for a known-arity fun; `None` for any fun.
        arity: Option<u32>,
    },
    /// An opaque resource handle.
    Resource,
}

impl Type {
    /// The singleton integer type for `n`: `Integer { min: n, max: n }`.
    #[inline]
    pub fn integer_singleton(n: i64) -> Self {
        Type::Integer { min: n, max: n }
    }

    /// All small integers (those that fit in `i64`). Does not include bignums.
    #[inline]
    pub fn integer_any() -> Self {
        Type::Integer {
            min: i64::MIN,
            max: i64::MAX,
        }
    }

    /// Any atom (no specific atom pinned).
    #[inline]
    pub fn atom_any() -> Self {
        Type::Atom { specific: None }
    }

    /// Any tuple, regardless of arity.
    #[inline]
    pub fn tuple_any() -> Self {
        Type::Tuple { arity: None }
    }

    /// Any fun, regardless of arity.
    #[inline]
    pub fn fun_any() -> Self {
        Type::Fun { arity: None }
    }
}

// ---------------------------------------------------------------------------
// meet (intersection)
// ---------------------------------------------------------------------------

/// Compute the type intersection `a & b`.
///
/// The result is the most precise type whose members inhabit both `a` and `b`.
///
/// - `meet(Any, X) = X`
/// - `meet(None, X) = None`
/// - `meet(Integer{lo_a..hi_a}, Integer{lo_b..hi_b})` =
///   `Integer{max(lo_a,lo_b)..min(hi_a,hi_b)}` or `None` if disjoint.
/// - Same-kind types with compatible constraints: the more specific wins.
/// - Same-kind types with conflicting constraints: `None`.
/// - Different-kind types: `None` (a term cannot be both an integer and an atom).
///
/// # Example
///
/// ```
/// # use dreamvm_types::{Type, meet};
/// let a = Type::Integer { min: 0, max: 100 };
/// let b = Type::Integer { min: 50, max: 150 };
/// assert_eq!(meet(&a, &b), Type::Integer { min: 50, max: 100 });
/// ```
pub fn meet(a: &Type, b: &Type) -> Type {
    match (a, b) {
        // Identity rules.
        (Type::Any, x) | (x, Type::Any) => *x,
        (Type::None, _) | (_, Type::None) => Type::None,

        // Integer ranges.
        (
            Type::Integer {
                min: a_min,
                max: a_max,
            },
            Type::Integer {
                min: b_min,
                max: b_max,
            },
        ) => {
            let lo = (*a_min).max(*b_min);
            let hi = (*a_max).min(*b_max);
            if lo <= hi {
                Type::Integer { min: lo, max: hi }
            } else {
                Type::None
            }
        }

        // Scalar singletons.
        (Type::BigInt, Type::BigInt) => Type::BigInt,
        (Type::Float, Type::Float) => Type::Float,
        (Type::List, Type::List) => Type::List,
        (Type::Map, Type::Map) => Type::Map,
        (Type::Binary, Type::Binary) => Type::Binary,
        (Type::Pid, Type::Pid) => Type::Pid,
        (Type::Reference, Type::Reference) => Type::Reference,
        (Type::Port, Type::Port) => Type::Port,
        (Type::Resource, Type::Resource) => Type::Resource,

        // Atom: None is "any atom".
        (Type::Atom { specific: sa }, Type::Atom { specific: sb }) => match (sa, sb) {
            (None, None) => Type::atom_any(),
            (Some(a), None) | (None, Some(a)) => Type::Atom { specific: Some(*a) },
            (Some(a), Some(b)) => {
                if a == b {
                    Type::Atom { specific: Some(*a) }
                } else {
                    Type::None
                }
            }
        },

        // Tuple: None arity is "any tuple".
        (Type::Tuple { arity: aa }, Type::Tuple { arity: ba }) => match (aa, ba) {
            (None, None) => Type::tuple_any(),
            (Some(a), None) | (None, Some(a)) => Type::Tuple { arity: Some(*a) },
            (Some(a), Some(b)) => {
                if a == b {
                    Type::Tuple { arity: Some(*a) }
                } else {
                    Type::None
                }
            }
        },

        // Fun: None arity is "any fun".
        (Type::Fun { arity: aa }, Type::Fun { arity: ba }) => match (aa, ba) {
            (None, None) => Type::fun_any(),
            (Some(a), None) | (None, Some(a)) => Type::Fun { arity: Some(*a) },
            (Some(a), Some(b)) => {
                if a == b {
                    Type::Fun { arity: Some(*a) }
                } else {
                    Type::None
                }
            }
        },

        // Different base types: empty intersection.
        _ => Type::None,
    }
}

// ---------------------------------------------------------------------------
// join (union)
// ---------------------------------------------------------------------------

/// Compute the type union `a | b`.
///
/// The result is the smallest type in this lattice that covers both `a` and `b`.
///
/// This lattice does NOT represent arbitrary union types. When two concrete
/// types are joined and neither subsumes the other, the result widens to
/// `Any` (or the covering supertype for integer ranges and same-kind
/// generalisations). Widening preserves both inputs without claiming a union
/// that this descriptor representation cannot express.
///
/// - `join(None, X) = X`
/// - `join(Any, X) = Any`
/// - `join(Integer{lo_a..hi_a}, Integer{lo_b..hi_b})` =
///   `Integer{min(lo_a,lo_b)..max(hi_a,hi_b)}` (covering range).
/// - Different-kind types widen to `Any`.
///
/// # Example
///
/// ```
/// # use dreamvm_types::{Type, join};
/// let a = Type::Integer { min: 0, max: 10 };
/// let b = Type::Integer { min: 5, max: 20 };
/// assert_eq!(join(&a, &b), Type::Integer { min: 0, max: 20 });
/// ```
pub fn join(a: &Type, b: &Type) -> Type {
    match (a, b) {
        // Identity rules.
        (Type::None, x) | (x, Type::None) => *x,
        (Type::Any, _) | (_, Type::Any) => Type::Any,

        // Integer ranges: covering range.
        (
            Type::Integer {
                min: a_min,
                max: a_max,
            },
            Type::Integer {
                min: b_min,
                max: b_max,
            },
        ) => Type::Integer {
            min: (*a_min).min(*b_min),
            max: (*a_max).max(*b_max),
        },

        // Scalar singletons.
        (Type::BigInt, Type::BigInt) => Type::BigInt,
        (Type::Float, Type::Float) => Type::Float,
        (Type::List, Type::List) => Type::List,
        (Type::Map, Type::Map) => Type::Map,
        (Type::Binary, Type::Binary) => Type::Binary,
        (Type::Pid, Type::Pid) => Type::Pid,
        (Type::Reference, Type::Reference) => Type::Reference,
        (Type::Port, Type::Port) => Type::Port,
        (Type::Resource, Type::Resource) => Type::Resource,

        // Atom: widen to "any atom" unless both are the same specific atom.
        (Type::Atom { specific: sa }, Type::Atom { specific: sb }) => match (sa, sb) {
            (None, _) | (_, None) => Type::atom_any(),
            (Some(a), Some(b)) if a == b => Type::Atom { specific: Some(*a) },
            (Some(_), Some(_)) => Type::atom_any(),
        },

        // Tuple: widen to "any tuple" unless both have the same arity.
        (Type::Tuple { arity: aa }, Type::Tuple { arity: ba }) => match (aa, ba) {
            (None, _) | (_, None) => Type::tuple_any(),
            (Some(a), Some(b)) if a == b => Type::Tuple { arity: Some(*a) },
            (Some(_), Some(_)) => Type::tuple_any(),
        },

        // Fun: widen to "any fun" unless both have the same arity.
        (Type::Fun { arity: aa }, Type::Fun { arity: ba }) => match (aa, ba) {
            (None, _) | (_, None) => Type::fun_any(),
            (Some(a), Some(b)) if a == b => Type::Fun { arity: Some(*a) },
            (Some(_), Some(_)) => Type::fun_any(),
        },

        // Different base types: widen to Any.
        _ => Type::Any,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    // -- meet --

    #[test]
    fn meet_any_is_identity() {
        let x = Type::Integer { min: 0, max: 100 };
        assert_eq!(meet(&Type::Any, &x), x);
        assert_eq!(meet(&x, &Type::Any), x);
    }

    #[test]
    fn meet_none_absorbs() {
        let x = Type::Integer { min: 0, max: 100 };
        assert_eq!(meet(&Type::None, &x), Type::None);
        assert_eq!(meet(&x, &Type::None), Type::None);
    }

    #[test]
    fn meet_integer_overlap() {
        let a = Type::Integer { min: 0, max: 100 };
        let b = Type::Integer { min: 50, max: 150 };
        assert_eq!(meet(&a, &b), Type::Integer { min: 50, max: 100 });
    }

    #[test]
    fn meet_integer_disjoint_is_none() {
        let a = Type::Integer { min: 0, max: 10 };
        let b = Type::Integer { min: 20, max: 30 };
        assert_eq!(meet(&a, &b), Type::None);
    }

    #[test]
    fn meet_integer_singleton_in_range() {
        let a = Type::Integer { min: 0, max: 100 };
        let b = Type::integer_singleton(42);
        assert_eq!(meet(&a, &b), Type::integer_singleton(42));
    }

    #[test]
    fn meet_different_base_types_is_none() {
        assert_eq!(
            meet(&Type::Integer { min: 0, max: 10 }, &Type::Float),
            Type::None
        );
        assert_eq!(meet(&Type::Pid, &Type::Reference), Type::None);
    }

    #[test]
    fn meet_tuple_arity_conflict_is_none() {
        let a = Type::Tuple { arity: Some(2) };
        let b = Type::Tuple { arity: Some(3) };
        assert_eq!(meet(&a, &b), Type::None);
    }

    #[test]
    fn meet_tuple_any_narrows_to_specific() {
        let a = Type::tuple_any();
        let b = Type::Tuple { arity: Some(3) };
        assert_eq!(meet(&a, &b), Type::Tuple { arity: Some(3) });
    }

    // -- join --

    #[test]
    fn join_none_is_identity() {
        let x = Type::Integer { min: 0, max: 10 };
        assert_eq!(join(&Type::None, &x), x);
        assert_eq!(join(&x, &Type::None), x);
    }

    #[test]
    fn join_any_absorbs() {
        let x = Type::Integer { min: 0, max: 10 };
        assert_eq!(join(&Type::Any, &x), Type::Any);
        assert_eq!(join(&x, &Type::Any), Type::Any);
    }

    #[test]
    fn join_integer_ranges_cover() {
        let a = Type::Integer { min: 0, max: 10 };
        let b = Type::Integer { min: 5, max: 20 };
        assert_eq!(join(&a, &b), Type::Integer { min: 0, max: 20 });
    }

    #[test]
    fn join_different_types_widens_to_any() {
        assert_eq!(
            join(&Type::Integer { min: 0, max: 5 }, &Type::Float),
            Type::Any
        );
    }

    #[test]
    fn join_tuple_different_arities_widens_to_any_tuple() {
        let a = Type::Tuple { arity: Some(2) };
        let b = Type::Tuple { arity: Some(3) };
        assert_eq!(join(&a, &b), Type::Tuple { arity: None });
    }
}
