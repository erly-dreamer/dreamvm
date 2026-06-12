//! The `ReprView` projection surface -- narrow-`Term` N3 step 2 (ADR 0013).
//!
//! # What this is
//!
//! `ReprView<'a>` is a borrowed *projection* of a [`Term`]: a `Repr`-shaped
//! enum whose heap-backed arms borrow the term's payload rather than own it.
//! It is the API the ~7800 workspace `match &t.0 { Repr::X => }` inspection
//! sites migrate onto (narrow-`Term` N3 step 3, a mechanical `&t.0` ->
//! `t.view()` / `Repr::` -> `ReprView::` rename), and the API the storage
//! flip (N3 step 4) re-implements over the tagged `u64` word.
//!
//! TODAY (steps 1-2, on the still-boxed N0 `Repr` enum) `view()` is a thin
//! shim: each `ReprView` variant borrows the corresponding boxed `Repr`
//! payload. The projection model is what bounds the blast radius of the
//! eventual flip to `term.rs`/`tagged.rs` -- the downstream match surface
//! never changes, only the storage behind `view()` does. See
//! `docs/design/narrow-term-n3-playbook.md` section 5 for the full rationale
//! and `docs/crates/dreamvm-term.md` for the API contract.
//!
//! # The three projections
//!
//! - [`ReprView`] -- borrowed read projection, produced by [`Term::view`].
//!   Heap arms borrow (`&'a Vec<Term>` etc.); immediates carry the value.
//! - [`ReprViewMut`] -- borrowed mutable projection, produced by
//!   [`Term::view_mut`], for the rare in-place mutation sites
//!   (`match &mut t.0 { Repr::Tuple(v) => v.push(..) }`).
//! - [`ReprOwned`] -- by-value owned projection, produced by
//!   [`Term::into_repr_owned`], the projection-model sibling of the existing
//!   [`Term::into_repr`] for consumers that want to *own* the payload.
//!
//! # The pid/port wrinkle
//!
//! ADR 0013 section 5.4 flags pid/port as the one arm that, at N3 step 4,
//! cannot be borrowed: the tagged word holds only the packed
//! `{node_index, ...}`, so the canonical `Pid`/`Port` must be recovered by
//! value through the `NodeIndexTable`. TODAY the N0 enum still stores a
//! boxed `Pid`/`Port`, so `view()` borrows it (`ReprView::Pid(&'a Pid)`),
//! preserving the by-reference match shape every other arm has. Step 4 will
//! re-shape these two arms to a deferred packed-word arm plus a table-taking
//! `Term::as_pid(&self, table)` recovery accessor; the table-free
//! [`Term::as_pid`] / [`Term::as_port`] borrow accessors that exist today are
//! the migration target for the "I only need to know it is a pid" sites. No
//! downstream site needs the table to *match* on `ReprView::Pid`; only the
//! sites that materialize a canonical `Pid` (`pid_to_list`, ETF encode, `~p`)
//! reach the table, and those already carry a runtime context. Keeping the
//! arm by-reference today is the honest shim over N0 and the exact shape
//! step 3 renames onto.

use num_bigint::BigInt as NumBigInt;

use crate::bit_binary::BitBinary;
use crate::match_context::BinaryMatchContext;
use crate::resource::ResourceRef;
use crate::term::{FunClosure, Repr, SortedMap, Term};
use crate::{AtomIndex, Pid, Port, Ref};

/// A borrowed projection of a [`Term`]'s representation.
///
/// Produced by [`Term::view`]. Each variant mirrors a [`Repr`] arm; heap-
/// backed arms borrow the payload from the owning `Term`, immediates carry
/// the decoded value. This is the read-side match surface for term
/// inspection -- see the [module docs](self) for the projection model and the
/// pid/port wrinkle.
#[derive(Debug)]
pub enum ReprView<'a> {
    /// A small integer (`Repr::Int`).
    Int(i64),
    /// A bignum (`Repr::BigInt`), borrowed.
    BigInt(&'a NumBigInt),
    /// An IEEE 754 double (`Repr::Float`).
    Float(f64),
    /// An atom (`Repr::Atom`), borrowed.
    Atom(&'a AtomIndex),
    /// A reference (`Repr::Ref`), borrowed.
    Ref(&'a Ref),
    /// A closure (`Repr::Fun`), borrowed.
    Fun(&'a FunClosure),
    /// A port (`Repr::Port`), borrowed.
    ///
    /// Borrowed today (N0 stores a boxed `Port`); step 4 recovers it by value
    /// through the node-index table. See the [module docs](self).
    Port(&'a Port),
    /// A resource (`Repr::Resource`), borrowed.
    Resource(&'a ResourceRef),
    /// A pid (`Repr::Pid`), borrowed.
    ///
    /// Borrowed today (N0 stores a boxed `Pid`); step 4 recovers it by value
    /// through the node-index table. See the [module docs](self).
    Pid(&'a Pid),
    /// A tuple (`Repr::Tuple`), elements borrowed as a slice.
    Tuple(&'a [Term]),
    /// A small (sorted-Vec) map (`Repr::Map`), borrowed.
    Map(&'a SortedMap),
    /// A large (HAMT) map (`Repr::HamtMap`), borrowed.
    HamtMap(&'a imbl::HashMap<Term, Term>),
    /// The empty list (`Repr::Nil`).
    Nil,
    /// A cons cell (`Repr::Cons`): head (CAR) and tail (CDR) borrowed.
    Cons(&'a Term, &'a Term),
    /// A whole-byte binary (`Repr::Binary`), borrowed as a byte slice.
    Binary(&'a [u8]),
    /// A sub-byte bitstring (`Repr::BitBinary`), borrowed.
    BitBinary(&'a BitBinary),
    /// The internal non-value sentinel (`Repr::NonValue`).
    NonValue,
    /// An internal binary match context (`Repr::MatchContext`), borrowed.
    MatchContext(&'a BinaryMatchContext),
}

/// A mutably-borrowed projection of a [`Term`]'s representation.
///
/// Produced by [`Term::view_mut`], for the rare in-place mutation sites that
/// take `&mut` into a payload (e.g. `match &mut t.0 { Repr::Tuple(v) =>
/// v.push(..) }`). Most "mutation" already rebuilds a new `Term` through a
/// constructor; this projection serves the few that mutate in place.
///
/// Only the arms with a meaningful interior-mutable payload are exposed by
/// mutable reference; immediates and the unit arms (`Nil`, `NonValue`) carry
/// the value/marker, exactly as in [`ReprView`].
#[derive(Debug)]
pub enum ReprViewMut<'a> {
    /// A small integer (`Repr::Int`).
    Int(i64),
    /// A bignum (`Repr::BigInt`), mutably borrowed.
    BigInt(&'a mut NumBigInt),
    /// An IEEE 754 double (`Repr::Float`).
    Float(f64),
    /// An atom (`Repr::Atom`), mutably borrowed.
    Atom(&'a mut AtomIndex),
    /// A reference (`Repr::Ref`), mutably borrowed.
    Ref(&'a mut Ref),
    /// A closure (`Repr::Fun`), mutably borrowed.
    Fun(&'a mut FunClosure),
    /// A port (`Repr::Port`), mutably borrowed.
    Port(&'a mut Port),
    /// A resource (`Repr::Resource`), mutably borrowed.
    Resource(&'a mut ResourceRef),
    /// A pid (`Repr::Pid`), mutably borrowed.
    Pid(&'a mut Pid),
    /// A tuple (`Repr::Tuple`), elements mutably borrowed as a slice.
    Tuple(&'a mut Vec<Term>),
    /// A small (sorted-Vec) map (`Repr::Map`), mutably borrowed.
    Map(&'a mut SortedMap),
    /// A large (HAMT) map (`Repr::HamtMap`), mutably borrowed.
    HamtMap(&'a mut imbl::HashMap<Term, Term>),
    /// The empty list (`Repr::Nil`).
    Nil,
    /// A cons cell (`Repr::Cons`): head (CAR) and tail (CDR) mutably borrowed.
    Cons(&'a mut Term, &'a mut Term),
    /// A whole-byte binary (`Repr::Binary`), mutably borrowed.
    Binary(&'a mut Vec<u8>),
    /// A sub-byte bitstring (`Repr::BitBinary`), mutably borrowed.
    BitBinary(&'a mut BitBinary),
    /// The internal non-value sentinel (`Repr::NonValue`).
    NonValue,
    /// An internal binary match context (`Repr::MatchContext`), mutably borrowed.
    MatchContext(&'a mut BinaryMatchContext),
}

/// An owned, by-value projection of a [`Term`]'s representation.
///
/// Produced by [`Term::into_repr_owned`], the projection-model sibling of
/// [`Term::into_repr`]. Use where a consumer wants to *own* the payload (to
/// avoid a clone). At N3 step 4 this is the consumer that
/// `cons_dealloc`/`box_dealloc`s the word and yields the owned payloads;
/// today it moves the payloads out of the boxed N0 enum.
#[derive(Debug)]
pub enum ReprOwned {
    /// A small integer (`Repr::Int`).
    Int(i64),
    /// A bignum (`Repr::BigInt`), owned.
    BigInt(NumBigInt),
    /// An IEEE 754 double (`Repr::Float`).
    Float(f64),
    /// An atom (`Repr::Atom`), owned.
    Atom(AtomIndex),
    /// A reference (`Repr::Ref`), owned.
    Ref(Ref),
    /// A closure (`Repr::Fun`), owned.
    Fun(FunClosure),
    /// A port (`Repr::Port`), owned.
    Port(Port),
    /// A resource (`Repr::Resource`), owned.
    Resource(ResourceRef),
    /// A pid (`Repr::Pid`), owned.
    Pid(Pid),
    /// A tuple (`Repr::Tuple`), owned.
    Tuple(Vec<Term>),
    /// A small (sorted-Vec) map (`Repr::Map`), owned.
    Map(SortedMap),
    /// A large (HAMT) map (`Repr::HamtMap`), owned.
    HamtMap(imbl::HashMap<Term, Term>),
    /// The empty list (`Repr::Nil`).
    Nil,
    /// A cons cell (`Repr::Cons`): owned head (CAR) and tail (CDR).
    Cons(Term, Term),
    /// A whole-byte binary (`Repr::Binary`), owned.
    Binary(Vec<u8>),
    /// A sub-byte bitstring (`Repr::BitBinary`), owned.
    BitBinary(BitBinary),
    /// The internal non-value sentinel (`Repr::NonValue`).
    NonValue,
    /// An internal binary match context (`Repr::MatchContext`), owned.
    MatchContext(BinaryMatchContext),
}

impl Term {
    /// Project this term as a borrowed [`ReprView`].
    ///
    /// The hot inspection accessor: the ~7800 workspace `match &t.0 {
    /// Repr::X => }` sites migrate to `match t.view() { ReprView::X => }`
    /// (narrow-`Term` N3 step 3). TODAY this is a thin shim over the boxed N0
    /// `Repr` enum; step 4 re-implements it over the tagged `u64` word with no
    /// call-site change. See the [module docs](self::repr_view).
    #[inline]
    pub fn view(&self) -> ReprView<'_> {
        match &self.0 {
            Repr::Int(n) => ReprView::Int(*n),
            Repr::BigInt(n) => ReprView::BigInt(n),
            Repr::Float(v) => ReprView::Float(*v),
            Repr::Atom(a) => ReprView::Atom(a),
            Repr::Ref(r) => ReprView::Ref(r),
            Repr::Fun(c) => ReprView::Fun(c),
            Repr::Port(p) => ReprView::Port(p),
            Repr::Resource(r) => ReprView::Resource(r),
            Repr::Pid(p) => ReprView::Pid(p),
            Repr::Tuple(elems) => ReprView::Tuple(elems),
            Repr::Map(sm) => ReprView::Map(sm),
            Repr::HamtMap(hamt) => ReprView::HamtMap(hamt),
            Repr::Nil => ReprView::Nil,
            Repr::Cons(cell) => ReprView::Cons(&cell.0, &cell.1),
            Repr::Binary(bytes) => ReprView::Binary(bytes),
            Repr::BitBinary(bb) => ReprView::BitBinary(bb),
            Repr::NonValue => ReprView::NonValue,
            Repr::MatchContext(c) => ReprView::MatchContext(c),
        }
    }

    /// Project this term as a mutably-borrowed [`ReprViewMut`].
    ///
    /// For the rare in-place mutation sites. TODAY a thin shim over the boxed
    /// N0 enum; step 4 re-implements it over the tagged word. See the
    /// [module docs](self::repr_view).
    #[inline]
    pub fn view_mut(&mut self) -> ReprViewMut<'_> {
        match &mut self.0 {
            Repr::Int(n) => ReprViewMut::Int(*n),
            Repr::BigInt(n) => ReprViewMut::BigInt(n),
            Repr::Float(v) => ReprViewMut::Float(*v),
            Repr::Atom(a) => ReprViewMut::Atom(a),
            Repr::Ref(r) => ReprViewMut::Ref(r),
            Repr::Fun(c) => ReprViewMut::Fun(c),
            Repr::Port(p) => ReprViewMut::Port(p),
            Repr::Resource(r) => ReprViewMut::Resource(r),
            Repr::Pid(p) => ReprViewMut::Pid(p),
            Repr::Tuple(elems) => ReprViewMut::Tuple(elems),
            Repr::Map(sm) => ReprViewMut::Map(sm),
            Repr::HamtMap(hamt) => ReprViewMut::HamtMap(hamt),
            Repr::Nil => ReprViewMut::Nil,
            Repr::Cons(cell) => {
                let (head, tail) = &mut **cell;
                ReprViewMut::Cons(head, tail)
            }
            Repr::Binary(bytes) => ReprViewMut::Binary(bytes),
            Repr::BitBinary(bb) => ReprViewMut::BitBinary(bb),
            Repr::NonValue => ReprViewMut::NonValue,
            Repr::MatchContext(c) => ReprViewMut::MatchContext(c),
        }
    }

    /// Consume this term, projecting it as an owned [`ReprOwned`].
    ///
    /// The projection-model sibling of [`Term::into_repr`], for consumers that
    /// want to *own* the payload without cloning. TODAY this moves the
    /// payloads out of the boxed N0 enum (unboxing each `Box`); step 4
    /// `cons_dealloc`/`box_dealloc`s the tagged word. See the
    /// [module docs](self::repr_view).
    #[inline]
    pub fn into_repr_owned(self) -> ReprOwned {
        match self.into_repr() {
            Repr::Int(n) => ReprOwned::Int(n),
            Repr::BigInt(n) => ReprOwned::BigInt(*n),
            Repr::Float(v) => ReprOwned::Float(v),
            Repr::Atom(a) => ReprOwned::Atom(a),
            Repr::Ref(r) => ReprOwned::Ref(*r),
            Repr::Fun(c) => ReprOwned::Fun(*c),
            Repr::Port(p) => ReprOwned::Port(*p),
            Repr::Resource(r) => ReprOwned::Resource(*r),
            Repr::Pid(p) => ReprOwned::Pid(*p),
            Repr::Tuple(elems) => ReprOwned::Tuple(*elems),
            Repr::Map(sm) => ReprOwned::Map(*sm),
            Repr::HamtMap(hamt) => ReprOwned::HamtMap(*hamt),
            Repr::Nil => ReprOwned::Nil,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                ReprOwned::Cons(head, tail)
            }
            Repr::Binary(bytes) => ReprOwned::Binary(*bytes),
            Repr::BitBinary(bb) => ReprOwned::BitBinary(*bb),
            Repr::NonValue => ReprOwned::NonValue,
            Repr::MatchContext(c) => ReprOwned::MatchContext(*c),
        }
    }

    /// Reconstruct a [`Term`] from an owned [`ReprOwned`] projection.
    ///
    /// The inverse of [`Term::into_repr_owned`]: it consumes an owned-payload
    /// projection and rebuilds the storage. Use where a consumer destructured a
    /// term via `into_repr_owned`, handled some arms, and needs to rebuild the
    /// original term for the fall-through arms (e.g. an error path that wants
    /// the offending term back). TODAY this re-boxes the N0 enum; step 4
    /// re-implements it over the tagged `u64` word. See the
    /// [module docs](self::repr_view).
    pub fn from_repr_owned(owned: ReprOwned) -> Term {
        match owned {
            ReprOwned::Int(n) => Term(Repr::Int(n)),
            ReprOwned::BigInt(n) => Term(Repr::BigInt(Box::new(n))),
            ReprOwned::Float(v) => Term(Repr::Float(v)),
            ReprOwned::Atom(a) => Term(Repr::Atom(a)),
            ReprOwned::Ref(r) => Term(Repr::Ref(Box::new(r))),
            ReprOwned::Fun(c) => Term(Repr::Fun(Box::new(c))),
            ReprOwned::Port(p) => Term(Repr::Port(Box::new(p))),
            ReprOwned::Resource(r) => Term(Repr::Resource(Box::new(r))),
            ReprOwned::Pid(p) => Term(Repr::Pid(Box::new(p))),
            ReprOwned::Tuple(elems) => Term(Repr::Tuple(Box::new(elems))),
            ReprOwned::Map(sm) => Term(Repr::Map(Box::new(sm))),
            ReprOwned::HamtMap(hamt) => Term(Repr::HamtMap(Box::new(hamt))),
            ReprOwned::Nil => Term(Repr::Nil),
            ReprOwned::Cons(head, tail) => Term(Repr::Cons(Box::new((head, tail)))),
            ReprOwned::Binary(bytes) => Term(Repr::Binary(Box::new(bytes))),
            ReprOwned::BitBinary(bb) => Term(Repr::BitBinary(Box::new(bb))),
            ReprOwned::NonValue => Term(Repr::NonValue),
            ReprOwned::MatchContext(c) => Term(Repr::MatchContext(Box::new(c))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AtomIndex;

    fn atom(s: &str) -> Term {
        Term::from(AtomIndex::pack(s.parse().expect("valid atom"), 0, 0))
    }

    #[test]
    fn view_projects_every_immediate_arm() {
        assert!(matches!(Term::int(7).view(), ReprView::Int(7)));
        assert!(matches!(Term::float(1.5).view(), ReprView::Float(v) if v == 1.5));
        assert!(matches!(atom("ok").view(), ReprView::Atom(_)));
        assert!(matches!(Term::nil().view(), ReprView::Nil));
        assert!(matches!(Term::NON_VALUE.view(), ReprView::NonValue));
    }

    #[test]
    fn view_projects_heap_arms_by_reference() {
        let tup = Term::tuple(vec![Term::int(1), Term::int(2)]);
        match tup.view() {
            ReprView::Tuple(elems) => assert_eq!(elems.len(), 2),
            other => panic!("expected Tuple, got {other:?}"),
        }
        let list = Term::cons(Term::int(1), Term::nil());
        match list.view() {
            ReprView::Cons(h, t) => {
                assert!(matches!(h.view(), ReprView::Int(1)));
                assert!(matches!(t.view(), ReprView::Nil));
            }
            other => panic!("expected Cons, got {other:?}"),
        }
        let bin = Term::binary(vec![1, 2, 3]);
        match bin.view() {
            ReprView::Binary(b) => assert_eq!(b, &[1, 2, 3]),
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    #[test]
    fn view_mut_allows_in_place_tuple_mutation() {
        let mut tup = Term::tuple(vec![Term::int(1)]);
        match tup.view_mut() {
            ReprViewMut::Tuple(elems) => elems.push(Term::int(2)),
            other => panic!("expected Tuple, got {other:?}"),
        }
        match tup.view() {
            ReprView::Tuple(elems) => assert_eq!(elems.len(), 2),
            other => panic!("expected Tuple, got {other:?}"),
        }
    }

    #[test]
    fn into_repr_owned_yields_owned_payloads() {
        let tup = Term::tuple(vec![Term::int(1), Term::int(2)]);
        match tup.into_repr_owned() {
            ReprOwned::Tuple(elems) => assert_eq!(elems.len(), 2),
            other => panic!("expected Tuple, got {other:?}"),
        }
        let list = Term::cons(Term::int(9), Term::nil());
        match list.into_repr_owned() {
            ReprOwned::Cons(head, tail) => {
                assert!(matches!(head.view(), ReprView::Int(9)));
                assert!(matches!(tail.view(), ReprView::Nil));
            }
            other => panic!("expected Cons, got {other:?}"),
        }
    }

    #[test]
    fn view_and_into_repr_owned_agree_on_discriminant() {
        // The borrowed and owned projections must classify identically.
        let cases = [
            Term::int(3),
            Term::float(2.0),
            atom("x"),
            Term::nil(),
            Term::tuple(vec![Term::int(1)]),
            Term::cons(Term::int(1), Term::nil()),
            Term::binary(vec![7]),
            Term::map_from_pairs(vec![(atom("k"), Term::int(1))]),
        ];
        for t in cases {
            let view_tag = view_tag(&t.view());
            let owned_tag = owned_tag(&t.into_repr_owned());
            assert_eq!(view_tag, owned_tag, "view and into_repr_owned disagree");
        }
    }

    fn view_tag(v: &ReprView<'_>) -> &'static str {
        match v {
            ReprView::Int(_) => "int",
            ReprView::BigInt(_) => "bigint",
            ReprView::Float(_) => "float",
            ReprView::Atom(_) => "atom",
            ReprView::Ref(_) => "ref",
            ReprView::Fun(_) => "fun",
            ReprView::Port(_) => "port",
            ReprView::Resource(_) => "resource",
            ReprView::Pid(_) => "pid",
            ReprView::Tuple(_) => "tuple",
            ReprView::Map(_) => "map",
            ReprView::HamtMap(_) => "hamtmap",
            ReprView::Nil => "nil",
            ReprView::Cons(_, _) => "cons",
            ReprView::Binary(_) => "binary",
            ReprView::BitBinary(_) => "bitbinary",
            ReprView::NonValue => "nonvalue",
            ReprView::MatchContext(_) => "matchcontext",
        }
    }

    fn owned_tag(v: &ReprOwned) -> &'static str {
        match v {
            ReprOwned::Int(_) => "int",
            ReprOwned::BigInt(_) => "bigint",
            ReprOwned::Float(_) => "float",
            ReprOwned::Atom(_) => "atom",
            ReprOwned::Ref(_) => "ref",
            ReprOwned::Fun(_) => "fun",
            ReprOwned::Port(_) => "port",
            ReprOwned::Resource(_) => "resource",
            ReprOwned::Pid(_) => "pid",
            ReprOwned::Tuple(_) => "tuple",
            ReprOwned::Map(_) => "map",
            ReprOwned::HamtMap(_) => "hamtmap",
            ReprOwned::Nil => "nil",
            ReprOwned::Cons(_, _) => "cons",
            ReprOwned::Binary(_) => "binary",
            ReprOwned::BitBinary(_) => "bitbinary",
            ReprOwned::NonValue => "nonvalue",
            ReprOwned::MatchContext(_) => "matchcontext",
        }
    }
}
