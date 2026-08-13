//! Classify runtime BEAM values into a flat, copyable type lattice for
//! JIT guard tables.
//!
//! Each [`Type`] is a small `Copy` descriptor a compiled guard can store
//! directly. [`classify`] maps a `Term` to the most precise descriptor this
//! lattice can express; [`satisfies`] tests membership; [`meet`] intersects
//! two descriptors; [`join`] widens to the smallest descriptor that covers
//! both.
//!
//! # Example
//!
//! ```
//! use dreamvm_term::Term;
//! use dreamvm_types::{Type, classify, satisfies};
//!
//! let value = Term::from(42i64);
//! let ty = classify(&value);
//! assert_eq!(ty, Type::Integer { min: 42, max: 42 });
//! assert!(satisfies(&value, &ty));
//! ```
//!
//! # Background
//!
//! A BEAM runtime dispatches on a value's representation, but a JIT
//! specializing one call site only needs a few coarse facts: is this an
//! integer in a known range, an atom with a known identity, a tuple of a
//! fixed arity? This crate distills those facts into one `Copy` value so a
//! guard table can compare descriptors without an arena, a lifetime, or a
//! separate inference pass.
//!
//! # Main types
//!
//! - [`Type`]: the descriptor enum. [`Type::Any`] is the top of the lattice
//!   (every value satisfies it); [`Type::None`] is the bottom (no value
//!   satisfies it). The remaining variants are the concrete BEAM value
//!   categories.
//! - [`classify`]: derive the most precise [`Type`] for a `Term`.
//! - [`satisfies`]: test whether a `Term` inhabits a [`Type`].
//! - [`meet`] and [`join`]: intersect or widen two types.
//!
//! # Lattice rules
//!
//! ```text
//!   Any
//!    |
//!   (concrete categories: Integer, BigInt, Atom, Float, Tuple, ...)
//!    |
//!   None
//! ```
//!
//! - [`meet`] (intersection): `meet(Any, X) = X`; `meet(None, X) = None`;
//!   overlapping integer ranges merge; disjoint integer ranges yield
//!   [`Type::None`].
//! - [`join`] (union): `join(None, X) = X`; `join(Any, X) = Any`; integer
//!   ranges cover; incompatible concrete categories widen to [`Type::Any`].
//! - [`satisfies`]: `satisfies(_, Any) = true`; `satisfies(_, None) = false`.
//!
//! # Related crates
//!
//! - `dreamvm-term` supplies `Term`, the runtime value this lattice
//!   classifies, and is the only production dependency.
//! - `dreamvm-jit-cranelift` consumes `Type` entries in its guard tables and
//!   owns guard placement, profiling, and deoptimization.
//!
//! # Runtime stance and limitations
//!
//! Pure data and computation: no I/O, no async runtime, no scheduler, and no
//! VM-owned mutable state. The lattice is intentionally flat and cannot
//! represent arbitrary union types. Joining two incompatible concrete
//! categories widens to [`Type::Any`], so a guard that fails to narrow falls
//! back to the generic code path. Native records (OTP typed records) classify
//! as [`Type::Any`] so the JIT makes no assumptions about them.

#![forbid(unsafe_code)]

use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Type
// ---------------------------------------------------------------------------

/// A flat, `Copy` type descriptor for the DREAM JIT's type-guard machinery.
///
/// Each variant covers one shape in the BEAM term universe, at the granularity
/// the JIT needs to emit specialised code paths. The enum is `Copy` so it can
/// be stored directly in guard tables without boxing.
///
/// The lattice is flat: it does not represent arbitrary union types. When
/// narrowing cannot stay within one concrete category, a descriptor widens to
/// [`Type::Any`] and the guard falls back to the generic code path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    /// Top of the lattice. Every BEAM value satisfies `Any`.
    Any,
    /// Bottom of the lattice. No BEAM value satisfies `None`.
    None,
    /// An integer in the range `[min, max]` (both inclusive).
    ///
    /// `i64::MIN` / `i64::MAX` represent the open ends for values that
    /// fit in `i64`. Bignum integers (outside i64 range) are classified
    /// as [`Type::BigInt`], not `Integer`.
    Integer {
        /// Inclusive lower bound.
        min: i64,
        /// Inclusive upper bound.
        max: i64,
    },
    /// A bignum integer (outside the `i64` range). BEAM's `Repr::BigInt`.
    ///
    /// The JIT does not specialise on bignum ranges; this tag is present so
    /// [`classify`] is total and `satisfies(bignum, Type::Integer{...})`
    /// correctly returns `false`.
    BigInt,
    /// An IEEE 754 double. BEAM's `Repr::Float`.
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
    /// An opaque resource handle (`Repr::Resource`).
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
// classify
// ---------------------------------------------------------------------------

/// Classify a runtime `Term` to the most precise `Type` this lattice can
/// express.
///
/// The result is always a concrete type (never `Any` or `None`), except
/// for `Term::NON_VALUE` which maps to `Type::None` (it is not a valid
/// BEAM value). Callers that need to distinguish `NON_VALUE` from real
/// terms should check `Term::is_non_value()` before calling `classify`.
///
/// # Example
///
/// ```
/// # use dreamvm_types::{Type, classify};
/// # use dreamvm_term::Term;
/// let t = Term::from(42i64);
/// assert_eq!(classify(&t), Type::Integer { min: 42, max: 42 });
/// ```
pub fn classify(term: &Term) -> Type {
    match term.view() {
        ReprView::Int(n) => Type::Integer { min: n, max: n },
        ReprView::BigInt(_) => Type::BigInt,
        ReprView::Float(_) => Type::Float,
        // Every immediate atom carries a canonical process-wide registry index.
        // The registry is append-only, so pinning the index is a sound guard.
        ReprView::Atom(a) => Type::Atom {
            specific: Some(a.index()),
        },
        ReprView::Ref(_) => Type::Reference,
        ReprView::Fun(c) => Type::Fun {
            arity: Some(c.arity),
        },
        ReprView::Port(_) => Type::Port,
        ReprView::Resource(_) => Type::Resource,
        ReprView::Pid(_) => Type::Pid,
        ReprView::Tuple(elems) => Type::Tuple {
            arity: Some(elems.len() as u32),
        },
        ReprView::Map(_) | ReprView::HamtMap(_) => Type::Map,
        ReprView::Nil => Type::List,
        ReprView::Cons(_, _) => Type::List,
        ReprView::Binary(_) => Type::Binary,
        // A sub-byte bitstring classifies as Binary in this lattice (there is
        // no separate Bitstring type; the JIT type inference treats both as
        // the binary shape). The canonical-repr invariant means no sub-byte
        // BitBinary can exist as of bit-binary chunk 1, so this arm is
        // currently unreachable; it lands now so the lattice is total.
        ReprView::BitBinary(_) => Type::Binary,
        // NonValue is not a BEAM value; map to None (the empty type).
        ReprView::NonValue => Type::None,
        // A binary match context is an internal interpreter value, never a
        // BEAM value the type lattice classifies. Map to None.
        ReprView::MatchContext(_) => Type::None,
        // A native record (OTP 29 typed records) has no dedicated lattice type;
        // classify as `Any` so JIT type inference makes no assumptions about it
        // and the record opcodes fall to the interpreter (the JIT deopts on
        // record-bearing functions). Correctness over precision.
        ReprView::NativeRecord(_) => Type::Any,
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
/// generalisations). This is intentionally conservative for the JIT use
/// case: a failed type guard falls back to the generic code path.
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
// satisfies
// ---------------------------------------------------------------------------

/// Returns `true` iff `term` is a member of the type `ty`.
///
/// - `satisfies(_, Any)` is always `true`.
/// - `satisfies(_, None)` is always `false`.
/// - For concrete types, the runtime `Repr` is checked against the
///   type's constraints.
///
/// # Example
///
/// ```
/// # use dreamvm_types::{Type, satisfies};
/// # use dreamvm_term::Term;
/// assert!(satisfies(&Term::from(42i64), &Type::Integer { min: 0, max: 100 }));
/// assert!(!satisfies(&Term::from(42i64), &Type::Integer { min: 50, max: 100 }));
/// assert!(satisfies(&Term::from(42i64), &Type::Any));
/// assert!(!satisfies(&Term::from(42i64), &Type::None));
/// ```
pub fn satisfies(term: &Term, ty: &Type) -> bool {
    match ty {
        Type::Any => true,
        Type::None => false,
        Type::Integer { min, max } => match term.view() {
            ReprView::Int(n) => n >= *min && n <= *max,
            _ => false,
        },
        Type::BigInt => matches!(term.view(), ReprView::BigInt(_)),
        Type::Float => matches!(term.view(), ReprView::Float(_)),
        Type::Atom { specific } => match term.view() {
            ReprView::Atom(a) => match specific {
                None => true,
                // Immediate atom terms use the append-only canonical registry,
                // so a specific-index guard matches exactly that atom.
                Some(idx) => a.index() == *idx,
            },
            _ => false,
        },
        Type::Tuple { arity } => match term.view() {
            ReprView::Tuple(elems) => match arity {
                None => true,
                Some(n) => elems.len() == *n as usize,
            },
            _ => false,
        },
        Type::List => matches!(term.view(), ReprView::Nil | ReprView::Cons(_, _)),
        Type::Map => matches!(term.view(), ReprView::Map(_) | ReprView::HamtMap(_)),
        // Consistent with `classify`: a sub-byte bitstring is a member of
        // `Type::Binary` (no separate Bitstring type in this lattice). No
        // sub-byte BitBinary exists as of bit-binary chunk 1.
        Type::Binary => matches!(term.view(), ReprView::Binary(_) | ReprView::BitBinary(_)),
        Type::Pid => matches!(term.view(), ReprView::Pid(_)),
        Type::Reference => matches!(term.view(), ReprView::Ref(_)),
        Type::Port => matches!(term.view(), ReprView::Port(_)),
        Type::Resource => matches!(term.view(), ReprView::Resource(_)),
        Type::Fun { arity } => match term.view() {
            ReprView::Fun(c) => match arity {
                None => true,
                Some(n) => c.arity == *n,
            },
            _ => false,
        },
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{AtomIndex, Term};

    // -- classify --

    #[test]
    fn classify_integer_singleton() {
        let t = Term::from(5i64);
        assert_eq!(classify(&t), Type::Integer { min: 5, max: 5 });
    }

    #[test]
    fn classify_negative_integer() {
        let t = Term::from(-10i64);
        assert_eq!(classify(&t), Type::Integer { min: -10, max: -10 });
    }

    #[test]
    fn classify_float() {
        let t = Term::from(1.5_f64);
        assert_eq!(classify(&t), Type::Float);
    }

    #[test]
    fn classify_tuple_arity() {
        let t = Term::tuple(vec![Term::from(1i64), Term::from(2i64)]);
        assert_eq!(classify(&t), Type::Tuple { arity: Some(2) });
    }

    #[test]
    fn classify_nil_is_list() {
        let t = Term::nil();
        assert_eq!(classify(&t), Type::List);
    }

    #[test]
    fn classify_cons_is_list() {
        let head = Term::from(1i64);
        let tail = Term::nil();
        let t = Term::cons(head, tail);
        assert_eq!(classify(&t), Type::List);
    }

    #[test]
    fn classify_map() {
        let t = Term::map_from_pairs(vec![]);
        assert_eq!(classify(&t), Type::Map);
    }

    #[test]
    fn classify_binary() {
        let t = Term::binary(vec![0xDE, 0xAD]);
        assert_eq!(classify(&t), Type::Binary);
    }

    #[test]
    fn classify_bigint() {
        use num_bigint::BigInt;
        let n = BigInt::parse_bytes(b"99999999999999999999", 10).unwrap();
        let t = Term::bigint(n);
        assert_eq!(classify(&t), Type::BigInt);
    }

    #[test]
    fn classify_nonvalue_is_none_type() {
        assert_eq!(classify(&Term::NON_VALUE), Type::None);
    }

    // -- satisfies: canonical-index atom identity (task #40 flip) --

    fn atom_index_of(t: &Term) -> u32 {
        match t.view() {
            ReprView::Atom(a) => a.index(),
            _ => panic!("expected Repr::Atom"),
        }
    }

    /// Post the immediate-atom flip, every atom carries a canonical registry
    /// index. `satisfies` matches an atom against exactly its own canonical
    /// index, and NOT against a different atom's index -- the distinct-name
    /// soundness the old `UNTABLED_GEN` sentinel protected, now free by
    /// construction (distinct names => distinct indices).
    #[test]
    fn satisfies_atom_matches_its_own_canonical_index_only() {
        let bar = Term::atom("bar".parse().expect("valid atom"));
        let baz = Term::atom("baz".parse().expect("valid atom"));
        let bar_idx = atom_index_of(&bar);
        let baz_idx = atom_index_of(&baz);
        assert_ne!(
            bar_idx, baz_idx,
            "distinct names => distinct canonical indices"
        );
        assert!(satisfies(
            &bar,
            &Type::Atom {
                specific: Some(bar_idx)
            }
        ));
        assert!(
            !satisfies(
                &bar,
                &Type::Atom {
                    specific: Some(baz_idx)
                }
            ),
            "an atom must not satisfy a different atom's specific-index guard"
        );
    }

    /// The canonicalizing constructors agree: an atom built via `Term::atom` and
    /// one via `Term::from(AtomIndex::pack(..))` for the SAME name satisfy the
    /// SAME specific-index guard, regardless of the per-table index the source
    /// `AtomIndex` carried. This is what makes the JIT atom guard sound without
    /// an untabled/tabled distinction.
    #[test]
    fn satisfies_same_name_via_different_constructors_shares_the_index() {
        let via_atom = Term::atom("ok".parse().expect("valid atom"));
        let via_from = Term::from(AtomIndex::pack("ok".parse().expect("valid atom"), 999, 0));
        let idx = atom_index_of(&via_atom);
        assert!(satisfies(
            &via_atom,
            &Type::Atom {
                specific: Some(idx)
            }
        ));
        assert!(
            satisfies(
                &via_from,
                &Type::Atom {
                    specific: Some(idx)
                }
            ),
            "same name canonicalizes to the same index regardless of source table index"
        );
    }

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

    // -- satisfies --

    #[test]
    fn satisfies_any_always_true() {
        assert!(satisfies(&Term::from(42i64), &Type::Any));
        assert!(satisfies(&Term::nil(), &Type::Any));
    }

    #[test]
    fn satisfies_none_always_false() {
        assert!(!satisfies(&Term::from(42i64), &Type::None));
    }

    #[test]
    fn satisfies_integer_in_range() {
        let ty = Type::Integer { min: 0, max: 100 };
        assert!(satisfies(&Term::from(42i64), &ty));
        assert!(satisfies(&Term::from(0i64), &ty));
        assert!(satisfies(&Term::from(100i64), &ty));
    }

    #[test]
    fn satisfies_integer_out_of_range() {
        let ty = Type::Integer { min: 50, max: 100 };
        assert!(!satisfies(&Term::from(42i64), &ty));
        assert!(!satisfies(&Term::from(101i64), &ty));
    }

    #[test]
    fn satisfies_float_not_integer() {
        assert!(!satisfies(
            &Term::from(1.0_f64),
            &Type::Integer { min: 1, max: 1 }
        ));
    }

    #[test]
    fn satisfies_bigint_not_integer_range() {
        use num_bigint::BigInt;
        let n = BigInt::parse_bytes(b"999999999999999999999999", 10).unwrap();
        let t = Term::bigint(n);
        // BigInt is classified separately from Integer{..i64_range..}.
        assert!(!satisfies(
            &t,
            &Type::Integer {
                min: i64::MIN,
                max: i64::MAX
            }
        ));
        assert!(satisfies(&t, &Type::BigInt));
        assert!(satisfies(&t, &Type::Any));
    }

    #[test]
    fn satisfies_tuple_arity() {
        let t = Term::tuple(vec![Term::from(1i64)]);
        assert!(satisfies(&t, &Type::Tuple { arity: Some(1) }));
        assert!(!satisfies(&t, &Type::Tuple { arity: Some(2) }));
        assert!(satisfies(&t, &Type::tuple_any()));
    }

    #[test]
    fn satisfies_list_for_nil_and_cons() {
        assert!(satisfies(&Term::nil(), &Type::List));
        let head = Term::from(1i64);
        let tail = Term::nil();
        let cons = Term::cons(head, tail);
        assert!(satisfies(&cons, &Type::List));
        assert!(!satisfies(&Term::from(42i64), &Type::List));
    }

    // -- classify/satisfies invariant: satisfies(t, classify(t)) for every Repr arm --
    //
    // For each arm of `classify` (including previously-untested arms: atom,
    // ref, fun, port, resource, pid, HamtMap, MatchContext), assert that
    // `satisfies(&term, &classify(&term))` holds. This documents the
    // classify/satisfies contract and catches any divergence between the two
    // functions. Constructed inputs are correct here: this is a DREAM-internal
    // lattice invariant, not BEAM-observable behaviour.

    #[test]
    fn classify_satisfies_invariant_all_arms() {
        use dreamvm_term::match_context::BinaryMatchContext;
        use dreamvm_term::resource::{ErasedResource, ResourceRef};
        use dreamvm_term::{FunClosure, FunKind, Pid, Port, Ref};
        use num_bigint::BigInt;
        use std::any::Any;
        use std::sync::Arc;

        // --- term constructors ---

        let int_term = Term::from(7i64);
        let bigint_term = Term::bigint(BigInt::parse_bytes(b"99999999999999999999", 10).unwrap());
        let float_term = Term::from(1.5_f64);

        // Atom construction interns into the process-wide immediate registry.
        let atom_term = Term::atom("ok".parse().expect("valid atom"));

        // Ref
        let ref_inner =
            erly_symbols::Ref::new("nonode@nohost".parse().expect("valid atom"), 0, &[1, 2, 3])
                .expect("valid ref");
        let ref_term = Term::from(Ref::external(ref_inner));

        // Fun (arity 2)
        let atom_idx_for_fun = AtomIndex::pack("mod".parse().expect("valid atom"), 1, 0);
        let fun_term = Term::fun(FunClosure {
            module: atom_idx_for_fun.clone(),
            function: atom_idx_for_fun,
            arity: 2,
            fun_label: 0,
            env: vec![],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });

        // Port
        let port_inner =
            erly_symbols::Port::new("nonode@nohost".parse().expect("valid atom"), 1, 0);
        let port_term = Term::from(Port::external(port_inner));

        // Resource
        struct DummyRes;
        impl ErasedResource for DummyRes {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
        let resource_term =
            Term::resource(ResourceRef::from_erased(Arc::new(DummyRes), "DummyRes"));

        // Pid
        let pid_inner =
            erly_symbols::Pid::new("nonode@nohost".parse().expect("valid atom"), 0, 0, 0);
        let pid_term = Term::from(Pid::external(pid_inner));

        // Tuple
        let tuple_term = Term::tuple(vec![Term::from(1i64), Term::from(2i64)]);

        // Map (small, <= 32 entries -> Repr::Map)
        let map_term = Term::map_from_pairs(vec![(Term::from(1i64), Term::from(2i64))]);

        // HamtMap (> 32 entries -> Repr::HamtMap)
        let large_pairs: Vec<(Term, Term)> = (0i64..=33)
            .map(|i| (Term::from(i), Term::from(i * 2)))
            .collect();
        let hamt_term = Term::map_from_pairs(large_pairs);

        // Nil
        let nil_term = Term::nil();

        // Cons
        let cons_term = Term::cons(Term::from(1i64), Term::nil());

        // Binary
        let binary_term = Term::binary(vec![0xDE, 0xAD]);

        // NonValue -> Type::None; satisfies(_, None) is always false,
        // which IS correct: no real term inhabits Type::None.
        // Verify classify returns None and satisfies returns false.
        assert_eq!(classify(&Term::NON_VALUE), Type::None);
        assert!(!satisfies(&Term::NON_VALUE, &Type::None));

        // MatchContext -> Type::None (internal interpreter value, not a BEAM term).
        let mc_term = Term::match_context(BinaryMatchContext::from_bytes(Arc::from(
            [0xCAu8, 0xFE].as_slice(),
        )));
        assert_eq!(classify(&mc_term), Type::None);
        assert!(!satisfies(&mc_term, &Type::None));

        // For all concrete terms, satisfies(t, classify(t)) must hold.
        let concrete: &[(&str, &Term)] = &[
            ("Int", &int_term),
            ("BigInt", &bigint_term),
            ("Float", &float_term),
            ("Atom(untabled)", &atom_term),
            ("Ref", &ref_term),
            ("Fun", &fun_term),
            ("Port", &port_term),
            ("Resource", &resource_term),
            ("Pid", &pid_term),
            ("Tuple", &tuple_term),
            ("Map", &map_term),
            ("HamtMap", &hamt_term),
            ("Nil", &nil_term),
            ("Cons", &cons_term),
            ("Binary", &binary_term),
        ];
        for (label, term) in concrete {
            let ty = classify(term);
            assert!(
                satisfies(term, &ty),
                "satisfies(t, classify(t)) failed for {label}: classify = {ty:?}"
            );
        }
    }
}
