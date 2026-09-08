//! Safe projections over a [`Term`]'s tagged representation.
//!
//! # The three projections
//!
//! - [`ReprView`] -- borrowed read projection, produced by [`Term::view`].
//!   Heap-backed variants borrow their payload; immediate variants carry a
//!   value.
//! - [`ReprViewMut`] -- borrowed mutable projection, produced by
//!   [`Term::view_mut`], for the few VM paths that update a payload in place.
//! - [`ReprOwned`] -- by-value owned projection, produced by
//!   [`Term::into_repr_owned`], for consumers that need ownership without an
//!   extra clone.

use num_bigint::BigInt as NumBigInt;
use smallvec::SmallVec;

use crate::bit_binary::BitBinary;
use crate::match_context::BinaryMatchContext;
use crate::resource::ResourceRef;
use crate::tagged::{self, Boxed};
use crate::term::{FunClosure, SortedMap, Term};
use crate::{AtomIndex, BinaryRefcInfo, Pid, Port, Ref};

/// A borrowed projection of a [`Term`]'s representation.
///
/// Produced by [`Term::view`]. Heap-backed variants borrow the payload from the
/// owning term; immediate variants carry the decoded value.
#[derive(Debug)]
pub enum ReprView<'a> {
    /// A small integer.
    Int(i64),
    /// A bignum, borrowed.
    BigInt(&'a NumBigInt),
    /// An IEEE 754 double.
    Float(f64),
    /// An atom, borrowed.
    Atom(&'a AtomIndex),
    /// A reference, borrowed.
    Ref(&'a Ref),
    /// A closure, borrowed.
    Fun(&'a FunClosure),
    /// A port, borrowed.
    Port(&'a Port),
    /// A resource, borrowed.
    Resource(&'a ResourceRef),
    /// A pid, borrowed.
    Pid(&'a Pid),
    /// A tuple, elements borrowed as a slice.
    Tuple(&'a [Term]),
    /// A small (sorted-Vec) map, borrowed.
    Map(&'a SortedMap),
    /// A large (HAMT) map, borrowed.
    HamtMap(&'a crate::HamtStore),
    /// The empty list.
    Nil,
    /// A cons cell: head (CAR) and tail (CDR) borrowed.
    Cons(&'a Term, &'a Term),
    /// A whole-byte binary, borrowed as a byte slice.
    Binary(&'a [u8]),
    /// A sub-byte bitstring, borrowed.
    BitBinary(&'a BitBinary),
    /// The internal non-value sentinel.
    NonValue,
    /// An internal binary match context, borrowed.
    MatchContext(&'a BinaryMatchContext),
    /// A native-record instance (OTP 29 typed records), borrowed.
    NativeRecord(&'a crate::term::NativeRecord),
}

/// A mutably-borrowed projection of a [`Term`]'s representation.
///
/// Produced by [`Term::view_mut`], for the rare in-place mutation sites that
/// take `&mut` into a payload. Most operations construct a new [`Term`]; this
/// projection serves the few VM paths that deliberately update one in place.
///
/// Only the arms with a meaningful interior-mutable payload are exposed by
/// mutable reference; immediates and the unit arms (`Nil`, `NonValue`) carry
/// the value/marker, exactly as in [`ReprView`].
#[derive(Debug)]
pub enum ReprViewMut<'a> {
    /// A small integer.
    Int(i64),
    /// A bignum, mutably borrowed.
    BigInt(&'a mut NumBigInt),
    /// An IEEE 754 double.
    Float(f64),
    /// An atom. Atoms are immediate words with no in-place mutable payload, so,
    /// like `Int`, the canonical `AtomIndex` is carried by value, not borrowed.
    Atom(AtomIndex),
    /// A reference, mutably borrowed.
    Ref(&'a mut Ref),
    /// A closure, mutably borrowed.
    Fun(&'a mut FunClosure),
    /// A port, mutably borrowed.
    Port(&'a mut Port),
    /// A resource, mutably borrowed.
    Resource(&'a mut ResourceRef),
    /// A pid, mutably borrowed.
    Pid(&'a mut Pid),
    /// A tuple, elements mutably borrowed as a slice.
    Tuple(&'a mut smallvec::SmallVec<[Term; 4]>),
    /// A small (sorted-Vec) map, mutably borrowed.
    Map(&'a mut SortedMap),
    /// A large (HAMT) map, read-only even through the mutable projection.
    ///
    /// HAMT nodes are structurally shared and their term entries must remain
    /// heap-independent. Exposing `&mut` would let safe callers insert a
    /// process-arena term that the collector deliberately does not trace.
    HamtMap(&'a crate::HamtStore),
    /// The empty list.
    Nil,
    /// A cons cell: head (CAR) and tail (CDR) mutably borrowed.
    Cons(&'a mut Term, &'a mut Term),
    /// A whole-byte binary, read-only even through the mutable projection.
    ///
    /// Binary bytes and their backing window are immutable. Callers construct
    /// a replacement term rather than mutating storage or hidden offsets.
    Binary(&'a [u8]),
    /// A sub-byte bitstring, mutably borrowed.
    BitBinary(&'a mut BitBinary),
    /// The internal non-value sentinel.
    NonValue,
    /// An internal binary match context, mutably borrowed.
    MatchContext(&'a mut BinaryMatchContext),
    /// A native-record instance (OTP 29 typed records), mutably borrowed.
    NativeRecord(&'a mut crate::term::NativeRecord),
}

/// An owned, by-value projection of a [`Term`]'s representation.
///
/// Produced by [`Term::into_repr_owned`]. Use it when a consumer needs to own
/// the payload without cloning the term first.
#[derive(Debug)]
pub enum ReprOwned {
    /// A small integer.
    Int(i64),
    /// A bignum, owned.
    BigInt(NumBigInt),
    /// An IEEE 754 double.
    Float(f64),
    /// An atom, owned.
    Atom(AtomIndex),
    /// A reference, owned.
    Ref(Ref),
    /// A closure, owned.
    Fun(FunClosure),
    /// A port, owned.
    Port(Port),
    /// A resource, owned.
    Resource(ResourceRef),
    /// A pid, owned.
    Pid(Pid),
    /// A tuple, owned.
    Tuple(Vec<Term>),
    /// A small (sorted-Vec) map, owned.
    Map(SortedMap),
    /// A large (HAMT) map, owned.
    HamtMap(crate::HamtStore),
    /// The empty list.
    Nil,
    /// A cons cell: owned head (CAR) and tail (CDR).
    Cons(Term, Term),
    /// A whole-byte binary, owned.
    Binary(Vec<u8>),
    /// A sub-byte bitstring, owned.
    BitBinary(BitBinary),
    /// The internal non-value sentinel.
    NonValue,
    /// An internal binary match context, owned.
    MatchContext(BinaryMatchContext),
    /// A native-record instance (OTP 29 typed records), owned.
    NativeRecord(crate::term::NativeRecord),
}

impl Term {
    /// Project this term as a borrowed [`ReprView`].
    ///
    /// This is the normal read-side inspection API. It keeps tagged storage
    /// private and borrows heap-backed payloads from `self`.
    #[inline]
    pub fn view(&self) -> ReprView<'_> {
        tagged::view(self)
    }

    /// Project this term as a mutably-borrowed [`ReprViewMut`].
    ///
    /// The tagged-word dereference remains internal to this crate.
    #[inline]
    pub fn view_mut(&mut self) -> ReprViewMut<'_> {
        // Under the copying collector, `Term::clone` intentionally aliases
        // boxed roots and cons cells. A unique borrow of one wrapper therefore
        // does not prove unique ownership of the pointed-to payload. Copy the
        // value into the current process arena (or the heap-independent fallback
        // outside a slot) before exposing any mutable reference.
        #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
        {
            let unique = self.copy_into(&mut crate::Arena::current());
            *self = unique;
        }
        tagged::view_mut(self)
    }

    /// Consume this term, projecting it as an owned [`ReprOwned`].
    ///
    /// Use this when destructuring a term by value would otherwise require a
    /// payload clone. The tagged-word ownership transfer remains internal.
    #[inline]
    pub fn into_repr_owned(self) -> ReprOwned {
        tagged::into_owned(self)
    }

    /// Reconstruct a [`Term`] from an owned [`ReprOwned`] projection.
    ///
    /// The inverse of [`Term::into_repr_owned`]: it consumes an owned-payload
    /// projection and rebuilds the storage. Use where a consumer destructured a
    /// term via `into_repr_owned`, handled some variants, and needs to rebuild
    /// the value for a fall-through path.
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
            // `ReprOwned` is public and callers may construct this variant from
            // process-local terms. Re-enter through the checked constructor so
            // structurally shared HAMT nodes never retain arena pointers.
            ReprOwned::HamtMap(hamt) => Term::hamt_map(hamt),
            ReprOwned::Nil => Term::nil(),
            ReprOwned::Cons(head, tail) => Term::cons(head, tail),
            ReprOwned::Binary(bytes) => Term::binary(bytes),
            ReprOwned::BitBinary(bb) => Term::from_boxed(Boxed::BitBinary(bb)),
            ReprOwned::NonValue => Term::NON_VALUE,
            ReprOwned::MatchContext(c) => Term::from_boxed(Boxed::MatchContext(c)),
            ReprOwned::NativeRecord(rec) => Term::from_boxed(Boxed::NativeRecord(Box::new(rec))),
        }
    }

    /// Heap words owned by this term's outer object, excluding recursively
    /// referenced subterms.
    ///
    /// This is the non-recursive counterpart to [`heap_word_size`](Self::heap_word_size).
    /// It is useful when a graph walk already deduplicates cons cells and boxed
    /// payloads and needs to add each object's physical BEAM word footprint once.
    pub fn shallow_heap_word_size(&self) -> u64 {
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
        fn map_words(n: u64) -> u64 {
            if n == 0 {
                3
            } else {
                // (N + 3) flatmap frame + (N + 1) keys tuple. Key and value
                // subterms are counted by the enclosing graph walk.
                (n + 3) + (n + 1)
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
            ReprView::Pid(pid) => pid.beam_heap_words(),
            ReprView::Port(port) => port.beam_heap_words(),
            ReprView::Ref(reference) => reference.beam_heap_words(),
            ReprView::Float(_) => 2,
            ReprView::BigInt(b) => {
                use num_traits::Signed;
                bignum_words(b.abs().bits())
            }
            ReprView::Fun(f) => FUN_SIZE + f.env.len() as u64,
            ReprView::Tuple(elems) => {
                if elems.is_empty() {
                    0 // global empty-tuple literal
                } else {
                    elems.len() as u64 + 1
                }
            }
            ReprView::Cons(_, _) => 2,
            ReprView::Map(sm) => map_words(sm.as_slice().len() as u64),
            ReprView::HamtMap(hm) => map_words(hm.len() as u64),
            ReprView::Binary(b) => bytes_words(b.len() as u64),
            ReprView::BitBinary(bb) => bytes_words(bb.bit_len().div_ceil(8)),
            ReprView::Resource(_) => 3,
            // OTP native-record instance: `RECORD_INST_SIZE(FieldCount)` =
            // 2 header words (thing_word + record_definition) + one value word
            // per field, plus the transitive size of each field value
            // (`erl_record.h`).
            ReprView::NativeRecord(rec) => 2 + rec.fields.len() as u64,
            // Internal transient terms (in-progress bs_match contexts, the
            // NON_VALUE sentinel): not user-observable; never reach flat_size.
            ReprView::NonValue | ReprView::MatchContext(_) => 0,
        }
    }

    /// Structural size of this term in BEAM heap words, counting every
    /// subterm as if it were not shared.
    ///
    /// This is the canonical walk used by `erts_debug:flat_size/1` and
    /// `erts_debug:size/1`. It follows OTP 29's `size_object` for the term
    /// shapes DREAM can construct.
    /// Large maps remain a lower bound because DREAM's HAMT store does not
    /// expose OTP's HAMT node geometry. Identity wrappers retain their
    /// Internal/External shape, so the walk applies OTP's distinct heap sizes
    /// without guessing from node text.
    pub fn heap_word_size(&self) -> u64 {
        // OTP's `size_object` uses an explicit stack. Mirror that discipline so
        // a valid deeply nested term cannot overflow the Rust call stack. Do
        // not deduplicate addresses here: flat-size semantics count every
        // occurrence, including two references to the same immutable subterm.
        // Seed only children, not the root itself. Eight inline slots cover
        // the common small tuple/map/fun cases without a worklist allocation.
        let mut pending = SmallVec::<[&Term; 8]>::new();
        let mut total = self.shallow_heap_word_size();
        push_heap_word_children(self, &mut pending);

        while let Some(term) = pending.pop() {
            total += term.shallow_heap_word_size();
            push_heap_word_children(term, &mut pending);
        }

        total
    }

    /// Size in heap words counting each DISTINCT node once, the way OTP's
    /// `size_shared` does.
    ///
    /// [`Self::heap_word_size`] is the flat walk: it counts every occurrence,
    /// so a term reachable by several paths is counted several times and a
    /// compact DAG reports its tree size. This one keeps a visited set keyed
    /// by the term's tagged word -- the same identity `erts_debug:same/2`
    /// compares -- so a shared subterm contributes once.
    ///
    /// The difference is not academic: `mk(N) -> X = mk(N-1), {X, X}` at depth
    /// 20 is 60 words here and 3 145 725 words flat, and OTP reports exactly
    /// those two numbers.
    ///
    /// Still a lower bound for large maps, for the same reason
    /// [`Self::heap_word_size`] is: DREAM's HAMT store does not expose
    /// OTP's HAMT node geometry.
    ///
    /// OTP source: `erts/emulator/beam/copy.c::size_shared`.
    pub fn shared_heap_word_size(&self) -> u64 {
        // Explicit worklist for the same reason the flat walk uses one: a
        // valid deeply-nested term must not overflow the Rust call stack.
        let mut pending = SmallVec::<[&Term; 8]>::new();
        let mut seen: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut total = 0u64;
        pending.push(self);

        while let Some(term) = pending.pop() {
            // Immediates have no heap identity and no size; keying them would
            // make two equal small integers collide into one "node".
            if term.shallow_heap_word_size() != 0 && !seen.insert(term.raw_word()) {
                continue;
            }
            total += term.shallow_heap_word_size();
            push_heap_word_children(term, &mut pending);
        }

        total
    }

    /// Visit every refcounted binary root structurally reachable from this
    /// term.
    ///
    /// Repeated occurrences are reported repeatedly, matching BEAM's off-heap
    /// header walk: two sub-binaries retaining the same allocation produce two
    /// descriptors with the same opaque `id`. Small binaries modelled through
    /// OTP's on-heap threshold are omitted. This doc-hidden method is a narrow
    /// VM diagnostic seam; callers must not use allocation identity as binary
    /// value identity.
    #[doc(hidden)]
    pub fn for_each_refc_binary(&self, mut visit: impl FnMut(BinaryRefcInfo)) {
        let mut pending = SmallVec::<[&Term; 8]>::new();
        pending.push(self);

        while let Some(term) = pending.pop() {
            let info = match term.view() {
                ReprView::Binary(_) => tagged::binary_data(term).and_then(|data| data.refc_info()),
                ReprView::BitBinary(bitstring) => bitstring.refc_info(),
                _ => None,
            };
            if let Some(info) = info {
                visit(info);
            }
            push_heap_word_children(term, &mut pending);
        }
    }

    /// Retire every raw writable leaf before this value crosses an owner.
    ///
    /// OTP's `copy_struct` pins recursively, including binaries nested under
    /// tuple, list, map, fun, and native-record containers. The ordinary raw
    /// representation clones those containers structurally, so the pin walk
    /// must cover the same transitive closure before any clone becomes
    /// externally visible.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn pin_legacy_writables_for_escape(&self) {
        self.walk_legacy_writables_for_escape(|| {});
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn walk_legacy_writables_for_escape(&self, mut observe_step: impl FnMut()) {
        // Match the copy walk's delayed memo: small values pay no table
        // allocation, while a large shared graph is folded by source word
        // before aliases can expand it into its occurrence tree. Recording
        // every heap word also bounds a malformed cyclic graph defensively.
        const SHARING_MEMO_THRESHOLD: usize = 64;

        let mut pending = SmallVec::<[&Term; 8]>::new();
        let mut seen = std::collections::HashSet::<u64>::new();
        let mut visited = 0usize;
        pending.push(self);

        while let Some(term) = pending.pop() {
            observe_step();
            let word = term.raw_word();
            if visited >= SHARING_MEMO_THRESHOLD && tagged::is_heap_word(word) && !seen.insert(word)
            {
                continue;
            }
            visited += 1;
            term.pin_legacy_writable_leaf_for_escape();
            push_heap_word_children(term, &mut pending);
        }
    }

    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fn legacy_writable_pin_step_count(&self) -> usize {
        let mut steps = 0;
        self.walk_legacy_writables_for_escape(|| steps += 1);
        steps
    }
}

/// Add every structural child of `term` to the flat-size worklist.
///
/// Visit order does not affect the sum, but head-first list traversal keeps the
/// worklist frontier bounded. Repeated references are intentionally pushed
/// repeatedly: [`Term::heap_word_size`] models OTP's structural `flat_size`,
/// not the distinct-allocation accounting performed by the moving collector.
fn push_heap_word_children<'a>(term: &'a Term, pending: &mut SmallVec<[&'a Term; 8]>) {
    match term.view() {
        ReprView::Fun(fun) => pending.extend(fun.env.iter()),
        ReprView::Tuple(elements) => pending.extend(elements.iter()),
        ReprView::Cons(head, tail) => {
            // LIFO: visit the head before advancing down the spine. A proper
            // list therefore retains only its next tail, not every prior head.
            pending.push(tail);
            pending.push(head);
        }
        ReprView::Map(map) => {
            for (key, value) in map {
                pending.push(key);
                pending.push(value);
            }
        }
        ReprView::HamtMap(map) => {
            for (key, value) in map {
                pending.push(key);
                pending.push(value);
            }
        }
        ReprView::NativeRecord(record) => {
            pending.extend(record.fields.iter().map(|(_, value)| value));
        }
        ReprView::Int(_)
        | ReprView::BigInt(_)
        | ReprView::Float(_)
        | ReprView::Atom(_)
        | ReprView::Ref(_)
        | ReprView::Port(_)
        | ReprView::Resource(_)
        | ReprView::Pid(_)
        | ReprView::Nil
        | ReprView::Binary(_)
        | ReprView::BitBinary(_)
        | ReprView::NonValue
        | ReprView::MatchContext(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AtomIndex, FunClosure, FunKind, NativeRecord, Pid, Port, Ref, VmIdentityDomain};

    fn atom(s: &str) -> Term {
        Term::from(AtomIndex::pack(s.parse().expect("valid atom"), 0, 0))
    }

    fn atom_index(s: &str) -> AtomIndex {
        AtomIndex::pack(s.parse().expect("valid atom"), 0, 0)
    }

    #[cfg(all(
        not(feature = "term-heap-kernel-migration"),
        not(feature = "safe-cons-box"),
        feature = "unsafe-arena"
    ))]
    #[test]
    fn legacy_writable_pin_walk_is_bounded_by_shared_graph_size() {
        fn shared_dag(depth: u32) -> Term {
            if depth == 0 {
                return Term::nil();
            }
            let child = shared_dag(depth - 1);
            Term::tuple(vec![child.clone(), child])
        }

        let source = shared_dag(24);
        let ReprView::Tuple(children) = source.view() else {
            panic!("shared DAG root must be a tuple")
        };
        assert_eq!(
            children[0].raw_word(),
            children[1].raw_word(),
            "the arena representation must retain the source alias"
        );

        let steps = source.legacy_writable_pin_step_count();
        assert!(
            steps <= 256,
            "a 24-node shared DAG required {steps} writable-pin steps"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn legacy_writable_pin_walk_reaches_distinct_and_shared_leases() {
        fn writable(capacity: usize, used: usize, byte: u8) -> Term {
            Term::writable_binary(capacity)
                .append_writable_bitstring(
                    &vec![byte; used],
                    (used * 8) as u64,
                    crate::WritableAppendMode::Private,
                )
                .expect("writable payload fits its capacity")
                .term
        }

        let shared = writable(600, 300, 0x5a);
        let shared_alias = shared.clone();
        let distinct = writable(700, 320, 0xa5);
        assert_eq!(shared.binary_referenced_byte_size(), Some(600));
        assert_eq!(distinct.binary_referenced_byte_size(), Some(700));

        let record = Term::native_record(NativeRecord {
            module: atom_index("pin_walk"),
            name: atom_index("payload"),
            is_exported: true,
            fields: vec![
                (atom_index("shared"), shared_alias),
                (atom_index("distinct"), distinct.clone()),
            ],
        });
        let fun = Term::fun(FunClosure {
            module: atom_index("pin_walk"),
            function: atom_index("retain"),
            arity: 0,
            fun_label: 0,
            env: vec![record, shared.clone()],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        let source = Term::map_from_pairs(vec![(atom("payload"), fun)]);
        let copied = source.copy_into(&mut crate::Arena::off_heap());

        assert_eq!(copied, source);
        assert_eq!(shared.binary_referenced_byte_size(), Some(300));
        assert_eq!(distinct.binary_referenced_byte_size(), Some(320));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn legacy_writable_pin_walk_crosses_hamt_and_detached_boundaries() {
        let writable = Term::writable_binary(600)
            .append_writable_bitstring(
                &vec![0x5a; 300],
                300 * 8,
                crate::WritableAppendMode::Private,
            )
            .expect("writable payload fits its capacity")
            .term;
        let pairs = (0..33)
            .map(|key| {
                let value = if key == 32 {
                    writable.clone()
                } else {
                    Term::int(key)
                };
                (Term::int(key), value)
            })
            .collect();
        let map = Term::map_from_pairs(pairs);

        assert!(matches!(map.view(), ReprView::HamtMap(_)));
        assert_eq!(
            writable.binary_referenced_byte_size(),
            Some(300),
            "HAMT construction must pin a writable value before sharing it"
        );
        assert_eq!(
            map.legacy_writable_pin_step_count(),
            67,
            "the pin walk must visit the HAMT root and every key/value root"
        );

        let detached = crate::OffHeapTerm::detach(&map);
        assert_eq!(detached.as_term(), &map);
        assert_eq!(writable.binary_referenced_byte_size(), Some(300));
    }

    #[test]
    fn refc_binary_walk_omits_small_values_and_preserves_large_root_aliases() {
        let small = Term::binary(vec![1, 2, 3]);
        let large = Term::binary(vec![7; 1_000]);
        let sub = large
            .binary_subrange(100, 100)
            .expect("large subrange retains its root");
        let nested = Term::tuple(vec![small, large, sub]);

        let mut infos = Vec::new();
        nested.for_each_refc_binary(|info| infos.push(info));
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].id, infos[1].id);
        assert_eq!(infos[0].size, 1_000);
        assert_eq!(infos[1].size, 1_000);
        assert_eq!(infos[0].refcount, infos[1].refcount);
        assert!(infos[0].refcount > 0);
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
    fn view_mut_does_not_mutate_a_cloned_sibling() {
        let original = Term::tuple(vec![Term::int(1)]);
        let mut updated = original.clone();

        match updated.view_mut() {
            ReprViewMut::Tuple(elems) => elems.push(Term::int(2)),
            other => panic!("expected Tuple, got {other:?}"),
        }

        match original.view() {
            ReprView::Tuple(elems) => assert_eq!(elems, &[Term::int(1)]),
            other => panic!("expected Tuple, got {other:?}"),
        }
        match updated.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems, &[Term::int(1), Term::int(2)])
            }
            other => panic!("expected Tuple, got {other:?}"),
        }
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[allow(unsafe_code)]
    #[test]
    fn owned_hamt_reconstruction_detaches_publicly_supplied_entries() {
        use crate::arena_kernel::Region;

        let mut region = Box::new(Region::new());
        let owner = crate::arena::ArenaOwner::new();
        // SAFETY: `region` outlives the guard and is reclaimed after it drops.
        let arena = unsafe {
            crate::arena::enter_current_arena((&raw mut *region) as *mut (), &owner, usize::MAX)
        };
        let list = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        assert!(list.first_arena_resident().is_some());

        let owned = ReprOwned::HamtMap([(atom("numbers"), list)].into_iter().collect());
        drop(arena);

        let rebuilt = Term::from_repr_owned(owned);
        assert!(
            rebuilt.first_arena_resident().is_none(),
            "public HAMT reconstruction must detach arena-resident entries"
        );

        region.bulk_reclaim();
        let ReprView::HamtMap(map) = rebuilt.view() else {
            panic!("expected reconstructed HAMT")
        };
        assert_eq!(
            map.get(&atom("numbers")).cloned(),
            Some(Term::cons(
                Term::int(1),
                Term::cons(Term::int(2), Term::nil())
            ))
        );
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
    fn shallow_heap_word_size_excludes_referenced_subterms() {
        let nested = Term::tuple(vec![
            Term::cons(Term::int(1), Term::nil()),
            Term::binary(vec![1, 2, 3]),
        ]);

        assert_eq!(nested.shallow_heap_word_size(), 3);
        assert_eq!(nested.heap_word_size(), 8);
        assert_eq!(
            Term::cons(Term::int(1), Term::nil()).shallow_heap_word_size(),
            2
        );
        assert_eq!(Term::binary(vec![1, 2, 3]).shallow_heap_word_size(), 3);
    }

    #[test]
    fn identity_heap_words_follow_internal_external_otp_shapes() {
        let domain = VmIdentityDomain::new();
        assert_eq!(
            Term::pid(domain.mint_pid(1, 0).unwrap()).shallow_heap_word_size(),
            0
        );
        assert_eq!(
            Term::port(domain.mint_port(1).unwrap()).shallow_heap_word_size(),
            0
        );
        assert_eq!(
            Term::reference(domain.mint_ref([1, 0, 0]).unwrap()).shallow_heap_word_size(),
            3
        );
        assert_eq!(
            Term::reference(domain.mint_pid_ref([1, 1 << 16, 0, 0x43, 0]).unwrap())
                .shallow_heap_word_size(),
            4
        );

        let node = erly_symbols::Atom::known("peer@heap.test");
        assert_eq!(
            Term::pid(Pid::external(erly_symbols::Pid::new(node.clone(), 1, 0, 4)))
                .shallow_heap_word_size(),
            4
        );
        assert_eq!(
            Term::port(Port::external(erly_symbols::Port::new(node.clone(), 1, 4)))
                .shallow_heap_word_size(),
            4
        );
        for (ids, expected) in [
            (&[1][..], 4),
            (&[1, 2, 3][..], 5),
            (&[1, 2, 3, 4][..], 6),
            (&[1, 2, 3, 4, 5][..], 6),
        ] {
            let reference = erly_symbols::Ref::new(node.clone(), 4, ids).expect("valid reference");
            assert_eq!(
                Term::reference(Ref::external(reference)).shallow_heap_word_size(),
                expected
            );
        }
    }

    #[test]
    fn heap_word_size_counts_repeated_subterm_occurrences() {
        let child = Term::tuple(vec![Term::binary(vec![1, 2, 3])]);
        let parent = Term::tuple(vec![child.clone(), child]);

        // parent tuple: 3; each child tuple: 2; each child binary: 3.
        // Flat size counts both child occurrences even when arena mode lets
        // their boxed payloads share storage.
        assert_eq!(parent.heap_word_size(), 3 + 2 * (2 + 3));
    }

    #[test]
    fn heap_word_size_handles_deep_tuple_and_list_head_on_a_small_stack() {
        const DEPTH: usize = 100_000;
        std::thread::Builder::new()
            .name("deep-flat-size".into())
            .stack_size(64 * 1024)
            .spawn(|| {
                let mut tuple = Term::int(0);
                for _ in 0..DEPTH {
                    tuple = Term::tuple(vec![tuple]);
                }
                assert_eq!(tuple.heap_word_size(), 2 * DEPTH as u64);

                let mut list_head = Term::int(0);
                for _ in 0..DEPTH {
                    list_head = Term::cons(list_head, Term::nil());
                }
                assert_eq!(list_head.heap_word_size(), 2 * DEPTH as u64);

                let mut proper_list = Term::nil();
                for value in 0..DEPTH {
                    proper_list = Term::cons(Term::int(value as i64), proper_list);
                }
                // Head-first LIFO traversal keeps only the next tail pending;
                // this long spine guards against retaining all prior heads.
                assert_eq!(proper_list.heap_word_size(), 2 * DEPTH as u64);
            })
            .expect("spawn deep flat-size test thread")
            .join()
            .expect("deep flat-size test thread must not overflow its stack");
    }

    #[test]
    fn heap_word_size_handles_deep_map_fun_and_record_values_on_a_small_stack() {
        const DEPTH: usize = 10_000;
        let _ = Term::from(AtomIndex::pack("key".parse().expect("valid atom"), 0, 0));
        let module = AtomIndex::pack("module".parse().expect("valid atom"), 0, 0);
        let function = AtomIndex::pack("function".parse().expect("valid atom"), 0, 0);
        let record_name = AtomIndex::pack("record".parse().expect("valid atom"), 0, 0);
        let field_name = AtomIndex::pack("field".parse().expect("valid atom"), 0, 0);
        std::thread::Builder::new()
            .name("deep-flat-size-composites".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let map_key = AtomIndex::pack("key".parse().expect("valid atom"), 0, 0);
                let mut map = Term::int(0);
                for _ in 0..DEPTH {
                    map = Term::map_from_pairs(vec![(Term::from(map_key.clone()), map)]);
                }
                assert_eq!(map.heap_word_size(), 6 * DEPTH as u64);

                let mut fun = Term::int(0);
                for _ in 0..DEPTH {
                    fun = Term::fun(FunClosure {
                        module: module.clone(),
                        function: function.clone(),
                        arity: 0,
                        fun_label: 0,
                        env: vec![fun],
                        index: 0,
                        old_index: 0,
                        old_uniq: 0,
                        new_uniq: None,
                        kind: FunKind::Local,
                        creator: None,
                    });
                }
                assert_eq!(fun.heap_word_size(), 8 * DEPTH as u64);

                let mut record = Term::int(0);
                for _ in 0..DEPTH {
                    record = Term::native_record(NativeRecord {
                        module: module.clone(),
                        name: record_name.clone(),
                        is_exported: true,
                        fields: vec![(field_name.clone(), record)],
                    });
                }
                assert_eq!(record.heap_word_size(), 3 * DEPTH as u64);
            })
            .expect("spawn composite flat-size test thread")
            .join()
            .expect("composite flat-size test thread must not overflow its stack");
    }

    #[test]
    fn heap_word_size_counts_large_map_children() {
        let pairs = (0..33)
            .map(|key| {
                let value = if key == 32 {
                    Term::binary(vec![1, 2, 3])
                } else {
                    Term::int(key)
                };
                (Term::int(key), value)
            })
            .collect();
        let map = Term::map_from_pairs(pairs);

        assert!(matches!(map.view(), ReprView::HamtMap(_)));
        // 33-entry flat-size map frame/key tuple: 70; one 3-byte heap binary: 3.
        assert_eq!(map.heap_word_size(), 73);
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
