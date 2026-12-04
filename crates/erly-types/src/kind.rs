//! Core lattice data types.
//!
//! These are the value types stored inside the BDD: [`AtomKind`] (the
//! per-decision leaf categories), the numeric helpers
//! ([`FloatLit`], [`IntRange`], [`IntBound`]), the [`MapShape`], and the
//! structural [`TypeKind`] view reconstructed on demand by the
//! `view` surface.
//!
//! [`Type`] handles and the per-kind constructors live
//! on [`TypeCtx`](crate::ctx::TypeCtx) in `ctx.rs`; this module carries
//! only the data shapes those constructors assemble.

use erly_symbols::{Atom, TypeRef};
use std::ops::Deref;
use std::sync::Arc;

use crate::ctx::Type;

/// A locally-bound type parameter (within a type definition or function
/// spec).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ParamId(pub u32);

/// A canonical wrapper around `f64` that satisfies `Eq + Hash`.
///
/// Equality and hashing are bitwise canonical:
/// - Any NaN equals any NaN (all NaN bit patterns hash identically and
///   compare equal).
/// - `+0.0` and `-0.0` are distinct (different bit patterns, and the
///   `Hash` impl uses `to_bits()` directly). This keeps `Eq + Hash`
///   consistent so the type can safely live in the BDD unique-table.
#[derive(Debug, Clone, Copy)]
pub struct FloatLit(pub f64);

impl PartialEq for FloatLit {
    fn eq(&self, other: &Self) -> bool {
        if self.0.is_nan() && other.0.is_nan() {
            // All NaN values are equal to each other in this
            // representation. The lattice does not distinguish NaN
            // payloads.
            true
        } else {
            // Bitwise equality so +0.0 and -0.0 are distinct, matching
            // the Hash impl which uses to_bits() for non-NaN values.
            self.0.to_bits() == other.0.to_bits()
        }
    }
}

impl Eq for FloatLit {}

impl std::hash::Hash for FloatLit {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // NaN canonicalizes to a single bit pattern; the lattice does
        // not distinguish NaN values.
        let bits = if self.0.is_nan() {
            f64::NAN.to_bits()
        } else {
            self.0.to_bits()
        };
        bits.hash(state);
    }
}

/// An integer range bound. Erlang integers are arbitrary precision in
/// theory but in practice typespecs use `integer()`, `non_neg_integer()`,
/// and similar concrete ranges. Finite bounds are `i128` (large enough
/// for any realistic spec); `NegInf` / `PosInf` are the open ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntBound {
    /// Unbounded negative infinity.
    NegInf,
    /// Concrete inclusive integer endpoint.
    Value(i128),
    /// Unbounded positive infinity.
    PosInf,
}

/// Integer interval with inclusive finite endpoints.
///
/// When the interval is nonempty (finite `low` not greater than finite
/// `high`), both endpoints are members; the `NegInf` / `PosInf` bounds
/// represent the open (unbounded) ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IntRange {
    /// Lower range endpoint.
    pub low: IntBound,
    /// Upper range endpoint.
    pub high: IntBound,
}

impl IntRange {
    /// Full integer range `(-inf, +inf)`.
    pub fn all() -> Self {
        IntRange {
            low: IntBound::NegInf,
            high: IntBound::PosInf,
        }
    }

    /// Single integer `[n, n]`.
    pub fn singleton(n: i128) -> Self {
        IntRange {
            low: IntBound::Value(n),
            high: IntBound::Value(n),
        }
    }

    /// Non-negative integers `[0, +inf)`.
    pub fn non_neg() -> Self {
        IntRange {
            low: IntBound::Value(0),
            high: IntBound::PosInf,
        }
    }

    /// Whether the interval is empty: concrete `low` greater than
    /// concrete `high`. A reversed range contains no integers (OTP maps
    /// reversed finite bounds to bottom, `erl_types.erl`), so it must
    /// never become a leaf the lattice treats as inhabited.
    pub(crate) fn is_empty_interval(&self) -> bool {
        matches!(
            (self.low, self.high),
            (IntBound::Value(low), IntBound::Value(high)) if low > high
        )
    }
}

/// Interval algebra shared by the BDD apply and leaf walks, kept next to
/// the range types so the two walkers cannot drift apart.
pub(crate) fn int_range_contains(outer: IntRange, inner: IntRange) -> bool {
    bound_le(outer.low, inner.low) && bound_le(inner.high, outer.high)
}

pub(crate) fn int_range_disjoint(a: IntRange, b: IntRange) -> bool {
    bound_lt(a.high, b.low) || bound_lt(b.high, a.low)
}

pub(crate) fn bound_le(a: IntBound, b: IntBound) -> bool {
    use IntBound::*;
    match (a, b) {
        (NegInf, _) => true,
        (_, PosInf) => true,
        (PosInf, _) | (_, NegInf) => false,
        (Value(x), Value(y)) => x <= y,
    }
}

pub(crate) fn bound_lt(a: IntBound, b: IntBound) -> bool {
    use IntBound::*;
    match (a, b) {
        (NegInf, NegInf) => false,
        (NegInf, _) => true,
        (PosInf, _) | (_, NegInf) => false,
        (_, PosInf) => true,
        (Value(x), Value(y)) => x < y,
    }
}

pub(crate) fn max_bound(a: IntBound, b: IntBound) -> IntBound {
    use IntBound::*;
    match (a, b) {
        (PosInf, _) | (_, PosInf) => PosInf,
        (NegInf, x) | (x, NegInf) => x,
        (Value(x), Value(y)) => Value(x.max(y)),
    }
}

pub(crate) fn min_bound(a: IntBound, b: IntBound) -> IntBound {
    use IntBound::*;
    match (a, b) {
        (NegInf, _) | (_, NegInf) => NegInf,
        (PosInf, x) | (x, PosInf) => x,
        (Value(x), Value(y)) => Value(x.min(y)),
    }
}

/// Map type shape: required entries, optional entries, and a catch-all
/// rest pattern.
///
/// Without a rest pattern the map is closed. Keys outside the explicit
/// entries are excluded. Map intersection and field-order equivalence
/// are decided for distinct singleton field keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MapShape {
    /// Required key-value field types.
    pub required: Vec<(Type, Type)>,
    /// Optional key-value field types.
    pub optional: Vec<(Type, Type)>,
    /// Catch-all domain and codomain types for remaining keys.
    pub rest: Option<(Type, Type)>,
}

/// The structural view of a type, reconstructed on demand from the BDD
/// via `view::to_kind`. Layered callers
/// match on this shape; the lattice itself works in BDD form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeKind {
    /// Top of the lattice. Contains every value.
    Any,
    /// Bottom of the lattice. Contains no value.
    None,
    /// A single atomic kind (one of the leaf type categories).
    Atom(AtomKind),
    /// Union of types. The lattice's `|`. Empty union is `None`.
    Union(Vec<Type>),
    /// Intersection of types. The lattice's `&`. Empty intersection is
    /// `Any`.
    Intersection(Vec<Type>),
    /// Negation of a type. `~T` contains every value not in `T`.
    Negation(Type),
}

/// The payload of [`AtomKind::ImproperList`].
///
/// Wraps `(head, term)` for the recursive list atom
/// `mu X. term | Cons(head, X)`. The constructor is crate-private so
/// callers outside `erly-types` cannot fabricate an `ImproperListAtom`
/// without going through [`TypeCtx`](crate::ctx::TypeCtx)'s validated
/// constructors. The accessor methods are `pub` so external callers
/// (oracle emitters, pretty-printers, view layers) can read the fields
/// after matching on [`AtomKind::ImproperList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImproperListAtom {
    head: Type,
    term: Type,
}

impl ImproperListAtom {
    /// Crate-private constructor. All callers outside this crate must
    /// go through [`crate::ctx::TypeCtx::improper_list_tail`] or the
    /// higher-level improper-list constructors.
    pub(crate) fn new(head: Type, term: Type) -> Self {
        Self { head, term }
    }

    /// The head element type: every spine element is drawn from `head`.
    pub fn head(&self) -> Type {
        self.head
    }

    /// The termination type: the spine ends with a value from `term`.
    pub fn term(&self) -> Type {
        self.term
    }
}

/// Immutable arguments carried by a named user type or opaque.
///
/// Empty arguments use no backing allocation. Non-empty arguments share one
/// immutable slice across BDD nodes and structural views, so cloning an
/// [`AtomKind::UserType`] or [`AtomKind::Opaque`] does not allocate or copy
/// the argument handles. [`TypeCtx`](crate::ctx::TypeCtx)'s constructors
/// continue to accept `Vec<Type>` and perform this conversion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct NamedTypeArgs(Option<Arc<[Type]>>);

impl NamedTypeArgs {
    /// Borrow the arguments as a slice.
    pub fn as_slice(&self) -> &[Type] {
        self.0.as_deref().unwrap_or_default()
    }
}

impl From<Vec<Type>> for NamedTypeArgs {
    fn from(args: Vec<Type>) -> Self {
        if args.is_empty() {
            Self(None)
        } else {
            Self(Some(args.into()))
        }
    }
}

impl AsRef<[Type]> for NamedTypeArgs {
    fn as_ref(&self) -> &[Type] {
        self.as_slice()
    }
}

impl Deref for NamedTypeArgs {
    type Target = [Type];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<'a> IntoIterator for &'a NamedTypeArgs {
    type Item = &'a Type;
    type IntoIter = std::slice::Iter<'a, Type>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Atomic (leaf) types. Compound types like tuples and functions are
/// still "atomic" at this level because they appear as a single decision
/// in the BDD.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AtomKind {
    /// A specific atom literal like `ok`.
    AtomLit(Atom),
    /// All atoms.
    AtomAny,
    /// An integer range.
    IntRange(IntRange),
    /// A specific float literal.
    FloatLit(FloatLit),
    /// All floats.
    Float,
    /// A bitstring with a unit (in bits) and base (also in bits).
    /// Erlang's `bitstring()` is `Bitstring { unit: 1, base: 0 }`;
    /// `binary()` is `Bitstring { unit: 8, base: 0 }`.
    Bitstring {
        /// Bitstring unit stride in bits.
        unit: u32,
        /// Fixed minimum bit prefix length.
        base: u32,
    },
    /// A tuple of fixed arity with element types.
    Tuple(Vec<Type>),
    /// All tuples, regardless of arity. The lattice top for tuples; the
    /// supertype of every concrete `Tuple(_)`. Distinct from `Any`,
    /// which contains non-tuples too.
    TupleAny,
    /// The empty list `[]`.
    EmptyList,
    /// A list cell. `Cons(H, T)` represents `[H | T]`.
    Cons(Type, Type),
    /// A proper list `[T]`. Equivalent semantically to a recursive
    /// `Cons(T, ProperList(T)) | EmptyList`, kept distinct for
    /// readability.
    ProperList(Type),
    /// A non-empty, possibly-improper list with a custom termination.
    /// The payload is an [`ImproperListAtom`] newtype; use
    /// [`crate::ctx::TypeCtx::improper_list_tail`] (or the higher-level
    /// constructors) to build one. The newtype's constructor is
    /// crate-private so the structural invariant is enforced by
    /// construction.
    ///
    /// Semantically the raw fixpoint `mu X. term | Cons(head, X)`: a
    /// value is either a terminator drawn from `term` or another cons
    /// cell of `head` whose tail recurses. The bare terminator is a
    /// member and need not be a list (e.g. `term = []` admits the bare
    /// empty list). OTP's
    /// `?nonempty_list(Contents, Termination)` / `?list(
    /// Contents, Termination, ?nonempty_qual)` (`erl_types.erl`) is the
    /// list-shaped wrapper `Cons(head, ImproperList(head, term))` built
    /// by [`TypeCtx::improper_list`](crate::ctx::TypeCtx::improper_list):
    /// a spine of one-or-more `head` elements ending in a value from
    /// `term`.
    ///
    /// Distinct from [`AtomKind::ProperList`], which fixes the
    /// termination at `nil`. `ProperList(H)` is semantically
    /// `EmptyList | ImproperList(H, nil)`; the two are kept apart so the
    /// common proper-list path stays cheap and only improper-list specs
    /// reach this atom. When `term` admits `nil`,
    /// `ImproperList(H, term)` includes the non-empty proper lists of
    /// `H`; the cross-atom rules in the BDD machinery decide those
    /// relationships.
    ImproperList(ImproperListAtom),
    /// A map type with required, optional, and rest entries.
    Map(MapShape),
    /// A function: domain types and a return type.
    Function(Vec<Type>, Type),
    /// All functions of any arity. Top of the function lattice.
    FunctionAny,
    /// All functions of any arity with a known return type. The Erlang
    /// type `fun((...) -> R)`: arity wildcarded, return type pinned.
    /// Strictly narrower than [`AtomKind::FunctionAny`] (when `R` is not
    /// `any()`), strictly broader than any specific
    /// [`AtomKind::Function`] arrow with range `<: R`. Semantically the
    /// (infinite) union `⋃_{k ≥ 0} Function([any; k], R)`.
    FunctionAnyArity(Type),
    /// Process identifier.
    Pid,
    /// Port identifier.
    Port,
    /// Reference.
    Reference,
    /// A locally-bound type parameter.
    Param(ParamId),
    /// A reference to a user-defined named type, with immutable,
    /// allocation-sharing type arguments.
    UserType(TypeRef, NamedTypeArgs),
    /// A reference to an opaque user-defined type, with type arguments.
    /// Distinct from [`AtomKind::UserType`] so the lattice can treat it
    /// nominally outside its defining module while remaining transparent
    /// inside it.
    Opaque(TypeRef, NamedTypeArgs),
}

#[cfg(test)]
mod tests {
    use super::{FloatLit, NamedTypeArgs};
    use crate::ctx::Type;
    use std::collections::HashSet;
    use std::sync::Arc;

    // NaN must equal NaN across different bit payloads so the
    // unique-table's HashMap invariants hold.
    #[test]
    fn float_lit_nan_equals_nan() {
        let a = FloatLit(f64::NAN);
        // A different NaN representation: payload bit and sign bit set.
        let b = FloatLit(f64::from_bits(0xfff8_0000_0000_0001));
        assert_eq!(a, b, "any NaN must equal any other NaN in FloatLit");
    }

    // A HashSet lookup relies on Eq agreeing with Hash across distinct
    // NaN bit patterns.
    #[test]
    fn float_lit_nan_hashset_contains() {
        let a = FloatLit(f64::NAN);
        let b = FloatLit(f64::from_bits(0xfff8_0000_0000_0001));
        let mut set = HashSet::new();
        set.insert(a);
        assert!(
            set.contains(&b),
            "HashSet must find a differently-payloaded NaN after inserting one"
        );
    }

    // +0.0 and -0.0 have different bit patterns and hash differently;
    // PartialEq must agree they are distinct.
    #[test]
    fn float_lit_positive_and_negative_zero_are_distinct() {
        let pos = FloatLit(0.0_f64);
        let neg = FloatLit(-0.0_f64);
        assert_ne!(pos, neg, "+0.0 and -0.0 must be distinct FloatLit values");
    }

    #[test]
    fn named_type_args_empty_without_shared_allocation() {
        let args = NamedTypeArgs::from(Vec::new());
        assert!(args.is_empty());
        assert!(
            args.0.is_none(),
            "zero-arity named types must not allocate shared storage"
        );
    }

    #[test]
    fn named_type_args_clone_shared_nonempty_storage_at_common_and_large_arities() {
        for arity in [1, 2, 128] {
            let args = NamedTypeArgs::from(
                (0..arity)
                    .map(|index| Type(index as u32))
                    .collect::<Vec<_>>(),
            );
            let cloned = args.clone();
            assert_eq!(args.as_slice(), cloned.as_slice());
            let (Some(original), Some(clone)) = (&args.0, &cloned.0) else {
                panic!("non-empty arguments must use shared storage");
            };
            assert!(
                Arc::ptr_eq(original, clone),
                "arity {arity} clone must retain the same backing allocation"
            );
        }
    }
}
