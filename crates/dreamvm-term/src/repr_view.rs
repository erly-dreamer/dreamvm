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

use std::sync::Arc;

use num_bigint::BigInt as NumBigInt;

use crate::bit_binary::BitBinary;
use crate::match_context::BinaryMatchContext;
use crate::resource::ResourceRef;
use crate::tagged::{self, Boxed};
use crate::term::{FunClosure, SortedMap, Term};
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
    /// A native-record instance (OTP 29 typed records), borrowed.
    NativeRecord(&'a crate::term::NativeRecord),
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
    /// An atom (`Repr::Atom`). Atoms are immediate words with no in-place
    /// mutable payload, so -- like `Int` -- the canonical `AtomIndex` is carried
    /// by value, not borrowed.
    Atom(AtomIndex),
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
    Tuple(&'a mut smallvec::SmallVec<[Term; 4]>),
    /// A small (sorted-Vec) map (`Repr::Map`), mutably borrowed.
    Map(&'a mut SortedMap),
    /// A large (HAMT) map (`Repr::HamtMap`), mutably borrowed.
    HamtMap(&'a mut imbl::HashMap<Term, Term>),
    /// The empty list (`Repr::Nil`).
    Nil,
    /// A cons cell (`Repr::Cons`): head (CAR) and tail (CDR) mutably borrowed.
    Cons(&'a mut Term, &'a mut Term),
    /// A whole-byte binary (`Repr::Binary`), mutably borrowed. arc B: the
    /// backing is a SHARED `Arc<[u8]>`, so this yields `&mut Arc<[u8]>` (rebind
    /// the whole handle, not the immutable bytes). No consumer mutates a binary
    /// through this arm -- binaries are immutable; it exists only for view_mut
    /// exhaustiveness.
    Binary(&'a mut Arc<[u8]>),
    /// A sub-byte bitstring (`Repr::BitBinary`), mutably borrowed.
    BitBinary(&'a mut BitBinary),
    /// The internal non-value sentinel (`Repr::NonValue`).
    NonValue,
    /// An internal binary match context (`Repr::MatchContext`), mutably borrowed.
    MatchContext(&'a mut BinaryMatchContext),
    /// A native-record instance (OTP 29 typed records), mutably borrowed.
    NativeRecord(&'a mut crate::term::NativeRecord),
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
    /// A native-record instance (OTP 29 typed records), owned.
    NativeRecord(crate::term::NativeRecord),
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
        tagged::view(self)
    }

    /// Project this term as a mutably-borrowed [`ReprViewMut`].
    ///
    /// For the rare in-place mutation sites. Re-implemented over the tagged
    /// `u64` word in `tagged::view_mut`; the unsafe deref is internal there.
    #[inline]
    pub fn view_mut(&mut self) -> ReprViewMut<'_> {
        tagged::view_mut(self)
    }

    /// Consume this term, projecting it as an owned [`ReprOwned`].
    ///
    /// The projection-model sibling of [`Term::into_repr`], for consumers that
    /// want to *own* the payload without cloning. Re-implemented over the
    /// tagged `u64` word in `tagged::into_owned` (it `cons_take`/`boxed_take`s
    /// the word); the unsafe take is internal there.
    #[inline]
    pub fn into_repr_owned(self) -> ReprOwned {
        tagged::into_owned(self)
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
            ReprOwned::Int(n) => Term::int(n),
            ReprOwned::BigInt(n) => Term::from_boxed(Boxed::BigInt(n)),
            ReprOwned::Float(v) => Term::float(v),
            // Atoms are immediate; rebuild via the canonicalizing constructor.
            ReprOwned::Atom(a) => Term::from(a),
            ReprOwned::Ref(r) => Term::from_boxed(Boxed::Ref(r)),
            ReprOwned::Fun(c) => Term::from_boxed(Boxed::Fun(Box::new(c))),
            ReprOwned::Port(p) => Term::from_boxed(Boxed::Port(p)),
            ReprOwned::Resource(r) => Term::from_boxed(Boxed::Resource(r)),
            ReprOwned::Pid(p) => Term::from_boxed(Boxed::Pid(p)),
            ReprOwned::Tuple(elems) => Term::from_boxed(Boxed::Tuple(elems.into())),
            ReprOwned::Map(sm) => Term::from_boxed(Boxed::Map(sm)),
            ReprOwned::HamtMap(hamt) => Term::from_boxed(Boxed::HamtMap(hamt)),
            ReprOwned::Nil => Term::nil(),
            ReprOwned::Cons(head, tail) => Term::cons(head, tail),
            ReprOwned::Binary(bytes) => Term::from_boxed(Boxed::Binary(bytes.into())),
            ReprOwned::BitBinary(bb) => Term::from_boxed(Boxed::BitBinary(bb)),
            ReprOwned::NonValue => Term::NON_VALUE,
            ReprOwned::MatchContext(c) => Term::from_boxed(Boxed::MatchContext(c)),
            ReprOwned::NativeRecord(rec) => Term::from_boxed(Boxed::NativeRecord(Box::new(rec))),
        }
    }

    /// Structural size of this term in BEAM heap words, counting every
    /// sub-term as if not shared (the "flat" size).
    ///
    /// This is the canonical term-size walk and the value `erts_debug:flat_size/1`
    /// / `erts_debug:size/1` report. It mirrors OTP 29's `size_object`
    /// (`erts/emulator/beam/copy.c`) word-for-word for every term shape DREAM
    /// can construct, and feeds the per-message accumulation
    /// `erts_msg_attached_data_size` folds into the GC need (`erl_gc.c`). The
    /// counts are byte-exact against C BEAM, not an approximation:
    /// `erts_debug:flat_size` is a documented differential surface, so a
    /// faithful word count is required, and a faithful count is also strictly
    /// the right input for the `max_heap_size` mailbox fold.
    ///
    /// Word budget per arm (OTP 64-bit, `copy.c::size_object`):
    /// - immediates (small Int / Atom / Nil / local Pid / local Port): 0 words.
    /// - Float: 2 (boxed header + 64-bit double).
    /// - BigInt: `1 + ceil(bits / 64)` (header + 64-bit limbs). An integer
    ///   inside the small range (`-2^59 .. 2^59-1`) is an immediate (0) even if
    ///   DREAM packs it slightly differently internally; the cost is decided by
    ///   the *value*, not DREAM's `Int`/`BigInt` tag, so the count matches BEAM.
    /// - local Ref: 3. DREAM has no node context at this layer, so pid/port/ref
    ///   are sized as local (the non-distributed case every flat_size consumer
    ///   observes); external pid/ref/port sizing is a documented residual.
    /// - Fun: `ERL_FUN_SIZE + num_free` (env count) + recursive env sizes.
    ///   `ERL_FUN_SIZE` is 7 words on OTP 29 (`sizeof(ErlFunThing)/sizeof(Eterm)`).
    /// - Tuple of N (N>=1): `N + 1` (boxed header + arity) + element sizes.
    ///   The empty tuple is a global literal: 0 words.
    /// - Cons: 2 (cell) + head size + tail size.
    /// - Flatmap (<=32 keys, N): `N + 3` + the keys tuple `N + 1` + value sizes.
    /// - Hashmap (>32 keys): OTP walks the HAMT nodes (`1 + bitcount +
    ///   header_arity` each). DREAM's map is an `imbl::HashMap`, not OTP's
    ///   collision-tree layout, so the per-node geometry cannot be reproduced
    ///   exactly; large maps reuse the flatmap shape as a faithful lower-bound.
    ///   Documented residual.
    /// - Binary (<=64 bytes): heap bits, `2 + ceil(bytes / 8)`.
    /// - Binary (>64 bytes): refc, fixed `ERL_REFC_BITS_SIZE` = 8 words.
    /// - BitBinary: heap bits from `ceil(bits/8)` bytes, or refc (8) past 64 B.
    /// - Resource: 3.
    /// - transient internal terms (NonValue, MatchContext): 0 (never reach a
    ///   flat_size call site).
    pub fn heap_word_size(&self) -> u64 {
        // OTP heap-bits / refc-binary split: a bitstring whose payload exceeds
        // 64 bytes lives off-heap behind a fixed-size BinRef + SubBits term.
        const ONHEAP_BYTES_LIMIT: u64 = 64;
        const REFC_BITS_SIZE: u64 = 8; // ERL_BIN_REF_SIZE(3) + ERL_SUB_BITS_SIZE(5)
        const FUN_SIZE: u64 = 7; // sizeof(ErlFunThing)/sizeof(Eterm), OTP 29
        // Small-int window: the 60-bit tagged signed range -2^59 .. 2^59-1.
        const SMALL_LIMIT: i128 = 1 << 59;

        fn bytes_words(bytes: u64) -> u64 {
            if bytes > ONHEAP_BYTES_LIMIT {
                REFC_BITS_SIZE
            } else {
                // heap_bin_size__: 2 + ceil(bytes / 8).
                2 + bytes.div_ceil(8)
            }
        }

        fn bignum_words(bits: u64) -> u64 {
            1 + bits.max(1).div_ceil(64)
        }

        // OTP flatmap: header + size word + a pointer to the keys tuple + N
        // value slots, plus the keys tuple itself (arity N + 1 words).
        // size_object: `sum += (N + 1) + 2` then recurses into the keys tuple
        // and the N values. Empty map -> 3 (the keys tuple is the global
        // empty-tuple literal, 0 words).
        fn map_words(entries_body: u64, n: u64) -> u64 {
            if n == 0 {
                3
            } else {
                // (N + 3) flatmap frame + (N + 1) keys tuple + entry bodies.
                (n + 3) + (n + 1) + entries_body
            }
        }

        match self.view() {
            ReprView::Int(i) => {
                let v = i128::from(i);
                if (-SMALL_LIMIT..SMALL_LIMIT).contains(&v) {
                    0
                } else {
                    // An i64 outside the small range is a bignum in BEAM.
                    bignum_words(128 - v.unsigned_abs().leading_zeros() as u64)
                }
            }
            ReprView::Atom(_) => 0,
            ReprView::Nil => 0,
            ReprView::Pid(_) => 0,
            ReprView::Port(_) => 0,
            ReprView::Ref(_) => 3,
            ReprView::Float(_) => 2,
            ReprView::BigInt(b) => {
                use num_traits::Signed;
                bignum_words(b.abs().bits())
            }
            ReprView::Fun(f) => {
                let env_words: u64 = f.env.iter().map(Term::heap_word_size).sum();
                FUN_SIZE + f.env.len() as u64 + env_words
            }
            ReprView::Tuple(elems) => {
                if elems.is_empty() {
                    0 // global empty-tuple literal
                } else {
                    let body: u64 = elems.iter().map(Term::heap_word_size).sum();
                    elems.len() as u64 + 1 + body
                }
            }
            ReprView::Cons(head, tail) => 2 + head.heap_word_size() + tail.heap_word_size(),
            ReprView::Map(sm) => map_words(
                sm.as_slice()
                    .iter()
                    .map(|(k, v)| k.heap_word_size() + v.heap_word_size())
                    .sum(),
                sm.as_slice().len() as u64,
            ),
            ReprView::HamtMap(hm) => map_words(
                hm.iter()
                    .map(|(k, v)| k.heap_word_size() + v.heap_word_size())
                    .sum(),
                hm.len() as u64,
            ),
            ReprView::Binary(b) => bytes_words(b.len() as u64),
            ReprView::BitBinary(bb) => bytes_words(bb.bit_len().div_ceil(8)),
            ReprView::Resource(_) => 3,
            // OTP native-record instance: `RECORD_INST_SIZE(FieldCount)` =
            // 2 header words (thing_word + record_definition) + one value word
            // per field, plus the transitive size of each field value
            // (`erl_record.h`).
            ReprView::NativeRecord(rec) => {
                let body: u64 = rec.fields.iter().map(|(_, v)| v.heap_word_size()).sum();
                2 + rec.fields.len() as u64 + body
            }
            // Internal transient terms (in-progress bs_match contexts, the
            // NON_VALUE sentinel): not user-observable; never reach flat_size.
            ReprView::NonValue | ReprView::MatchContext(_) => 0,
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
    fn heap_word_size_matches_otp_29_size_object() {
        // Every value here was cross-checked against
        // `mise exec erlang -- escript` running `erts_debug:flat_size/1`
        // on the mise.toml-pinned OTP 29. `heap_word_size` IS the
        // `erts_debug:flat_size/1` answer, so it must be byte-exact.

        // Immediates: 0 heap words.
        assert_eq!(Term::int(0).heap_word_size(), 0);
        assert_eq!(Term::int(42).heap_word_size(), 0);
        // Largest small int (2^59 - 1) is still immediate.
        assert_eq!(Term::int((1 << 59) - 1).heap_word_size(), 0);
        assert_eq!(Term::nil().heap_word_size(), 0);
        assert_eq!(atom("foo").heap_word_size(), 0);

        // Just past the small-int window the value becomes a bignum
        // (1 header + 1 limb), even though DREAM still packs it as `Int`.
        assert_eq!(Term::int(1 << 59).heap_word_size(), 2);
        assert_eq!(Term::int(1 << 60).heap_word_size(), 2);

        // Float: boxed header + 64-bit data word.
        assert_eq!(Term::float(1.5).heap_word_size(), 2);

        // Tuple of N (N>=1): N + 1; empty tuple is a global literal (0).
        assert_eq!(Term::tuple(vec![]).heap_word_size(), 0);
        assert_eq!(Term::tuple(vec![Term::int(1)]).heap_word_size(), 2);
        assert_eq!(
            Term::tuple(vec![Term::int(1), Term::int(2), Term::int(3)]).heap_word_size(),
            4
        );

        // Cons: 2 words per cell. [1,2,3] = 6.
        let list = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        );
        assert_eq!(list.heap_word_size(), 6);

        // Binary: heap bits (2 + ceil(bytes/8)) up to 64 bytes, refc (8) beyond.
        assert_eq!(Term::binary(vec![]).heap_word_size(), 2);
        assert_eq!(Term::binary(vec![1, 2, 3]).heap_word_size(), 3);
        assert_eq!(Term::binary(vec![0u8; 64]).heap_word_size(), 10);
        assert_eq!(Term::binary(vec![0u8; 65]).heap_word_size(), 8);
        assert_eq!(Term::binary(vec![0u8; 100]).heap_word_size(), 8);

        // Flatmap (<=32 keys): empty = 3; 1 key = 6 (3 frame + 2 keytuple + 1
        // value, all immediate); 2 keys = 8.
        assert_eq!(Term::map_from_pairs(vec![]).heap_word_size(), 3);
        assert_eq!(
            Term::map_from_pairs(vec![(atom("a"), Term::int(1))]).heap_word_size(),
            6
        );
        assert_eq!(
            Term::map_from_pairs(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))])
                .heap_word_size(),
            8
        );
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
            ReprView::NativeRecord(_) => "nativerecord",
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
            ReprOwned::NativeRecord(_) => "nativerecord",
        }
    }
}
