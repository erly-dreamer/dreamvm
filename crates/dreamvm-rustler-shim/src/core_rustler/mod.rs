//! Zero-staging Rustler `0.37.4` compatibility surface backed directly by
//! `BifCtx`, `ColdResourceTable`, and `OriginAlloc`.
//!
//! `Env<'a>` (`8 B` `Copy`) and `Term<'a>` (`16 B` `Copy`) encode and decode
//! directly against young/detached word buffers without intermediate semantic
//! AST documents.

use core::any::Any;
use core::cell::{Cell, RefCell};
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};
use std::collections::HashMap;
use std::panic::RefUnwindSafe;
use std::sync::{Arc, OnceLock};

use dreamvm_core_bif::nif_rustler_bridge::{
    DetachedArena, DetachedTermSlab, Env as BridgeEnv, MAX_NIF_BINARY_BYTES,
    MapIterator as BridgeMapIterator, NewBinary as BridgeNewBinary, NifAtom, NifBinary,
    NifBitstring, NifError as BridgeError, NifTerm, OwnedNifBinary, ResourceTableRef,
    TermType as BridgeTermType, is_immediate_word, with_nif_env,
};
use dreamvm_core_heap::TrackedBinBox;
#[cfg(feature = "big_integer")]
use dreamvm_core_heap::bigint::read_bigint_view;
use dreamvm_core_heap::binary::{ON_HEAP_BIN_LIMIT, alloc_binary_raw, extract_otp_bitstring_raw};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ColdRef, ResourceArc as ColdResourceArc,
};
use dreamvm_core_heap::etf_wire::{
    EtfContext, EtfEncodeErr, EtfEncodeOpts, ExportEntries, LocalFunEncoder, LocalFunWireMeta,
    ResolveLocalFunFn, VmIdentity, encode_etf_v131_bounded,
};
use dreamvm_core_heap::origin_alloc::{Binary as BinaryOrigin, OriginAlloc};
use dreamvm_core_heap::region::{BinBacking, OffHeapBinTable, TurnRead};
#[cfg(feature = "big_integer")]
use dreamvm_core_word::HDR_BIG_INT;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, EMPTY_TUPLE_RAW,
    HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, IMM_ATOM_TAG, IMM_BYTE_MASK,
    IMM_EMPTY_TUPLE_TAG, IMM_NIL_TAG, IMM_PID_TAG, IMM_PORT_TAG, NodeIdentityTable, RawWord,
    SMALL_MAX, SMALL_MIN, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};
use dreamvm_etf::core_wire::{
    CoreBinaryToTermOpts, binary_to_term_to_detached_with_exports, local_hash_seed,
};

pub mod runtime;
pub use runtime::{NifCallCtx, run_core_nif_on_ctx, run_core_nif_on_ctx_with_exception};

#[cfg(feature = "serde")]
#[path = "serde_impl.rs"]
pub mod serde;

#[cfg(feature = "serde")]
pub use serde::SerdeTerm;

pub use dreamvm_rustler_macros::{
    CoreNifException as NifException, CoreNifMap as NifMap, CoreNifRecord as NifRecord,
    CoreNifStruct as NifStruct, CoreNifTaggedEnum as NifTaggedEnum, CoreNifTuple as NifTuple,
    CoreNifUnitEnum as NifUnitEnum, CoreNifUntaggedEnum as NifUntaggedEnum,
};

const ARC_PIN_PAGE_SLOTS: usize = 16;
const TAG_IMM_BITS: u64 = 0b001;

#[inline(always)]
const fn is_cons_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_CONS || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
}

#[inline(always)]
const fn is_tuple_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_TUPLE || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_TUPLE)
}

#[inline(always)]
const fn map_bridge_type(t: BridgeTermType) -> TermType {
    match t {
        BridgeTermType::Atom => TermType::Atom,
        BridgeTermType::Binary | BridgeTermType::Bitstring => TermType::Binary,
        BridgeTermType::Float => TermType::Float,
        BridgeTermType::Fun => TermType::Fun,
        BridgeTermType::Integer => TermType::Integer,
        BridgeTermType::List | BridgeTermType::EmptyList => TermType::List,
        BridgeTermType::Map => TermType::Map,
        BridgeTermType::Pid => TermType::Pid,
        BridgeTermType::Port => TermType::Port,
        BridgeTermType::Ref => TermType::Ref,
        BridgeTermType::Tuple => TermType::Tuple,
        BridgeTermType::Unknown => TermType::Unknown,
    }
}

#[inline]
fn map_bridge_err(err: BridgeError) -> Error {
    match err {
        BridgeError::BadArg => Error::BadArg,
        BridgeError::Atom(s) => Error::Atom(s),
        BridgeError::RaiseAtom(s) => Error::RaiseAtom(s),
        BridgeError::RaiseTerm(_) | BridgeError::Term(_) => Error::BadArg,
    }
}

/// An ETF encode refused for size is `system_limit`, as an admission refusal is;
/// any other failure is a bad term.
fn map_etf_encode_err(err: EtfEncodeErr) -> Error {
    match err {
        EtfEncodeErr::SystemLimit => Error::RaiseAtom("system_limit"),
        _ => Error::BadArg,
    }
}

/// A VM's local funs as `term_to_binary/1` writes them for `caller`, which is
/// their creator in a VM without an `init` process.
struct CallerLocalFuns<'a> {
    vm: ResolveLocalFunFn<'a>,
    caller: RawWord,
}

impl LocalFunEncoder for CallerLocalFuns<'_> {
    fn lambda(&self, flags: u8, packed: u64) -> Option<LocalFunWireMeta> {
        self.vm.lambda(flags, packed)
    }

    fn creator(&self) -> Option<RawWord> {
        self.vm.creator().or(Some(self.caller))
    }
}

// ============================================================================
// Call-Scoped Type-Erased `Arc` Pinning Arena (`try_get_resource -> &'a T`)
// ============================================================================

struct ArcPinPage {
    slots: [OnceLock<Arc<dyn Any + Send + Sync>>; ARC_PIN_PAGE_SLOTS],
    next: OnceLock<Box<ArcPinPage, OriginAlloc<BinaryOrigin>>>,
}

impl ArcPinPage {
    fn new() -> Box<Self, OriginAlloc<BinaryOrigin>> {
        Box::new_in(
            Self {
                slots: core::array::from_fn(|_| OnceLock::new()),
                next: OnceLock::new(),
            },
            OriginAlloc::new(),
        )
    }
}

pub(crate) struct CoreArcPinArena {
    head: OnceLock<Box<ArcPinPage, OriginAlloc<BinaryOrigin>>>,
    count: Cell<usize>,
}

impl CoreArcPinArena {
    #[inline(always)]
    pub(crate) const fn new() -> Self {
        Self {
            head: OnceLock::new(),
            count: Cell::new(0),
        }
    }

    pub(crate) fn pin_any(&self, item: Arc<dyn Any + Send + Sync>) -> &(dyn Any + Send + Sync) {
        let idx = self.count.get();
        self.count.set(idx + 1);
        let page_idx = idx / ARC_PIN_PAGE_SLOTS;
        let slot_idx = idx % ARC_PIN_PAGE_SLOTS;

        let mut page = self.head.get_or_init(ArcPinPage::new).as_ref();
        for _ in 0..page_idx {
            page = page.next.get_or_init(ArcPinPage::new).as_ref();
        }
        let slot = page.slots.get(slot_idx).unwrap_or(&page.slots[0]);
        slot.get_or_init(|| item).as_ref()
    }
}

// ============================================================================
// Bridge Trait & `8 B Copy` `Env<'a>` + `16 B Copy` `Term<'a>`
// ============================================================================

pub(crate) trait ErasedBridge {
    fn pid_raw(&self) -> Option<RawWord>;
    fn make_ref_raw(&self) -> RawWord;
    fn intern_atom(&self, name: &str) -> Result<u32, Error>;
    fn existing_atom(&self, name: &str) -> Option<u32>;
    fn make_badarg_raw(&self) -> RawWord;
    fn tuple2_raw(&self, a: RawWord, b: RawWord) -> RawWord;
    fn make_tuple_raw(&self, elems: &[RawWord]) -> RawWord;
    fn get_tuple_raw(&self, raw: RawWord) -> Result<Vec<RawWord>, Error>;
    fn tuple_arity(&self, raw: RawWord) -> Result<usize, Error>;
    fn tuple_element_raw(&self, raw: RawWord, idx0: usize) -> Result<RawWord, Error>;
    fn boxed_term_type(&self, raw: RawWord) -> TermType;
    fn raw_bridge_type(&self, raw: RawWord) -> BridgeTermType;
    fn eq_exact(&self, a: RawWord, b: RawWord) -> bool;
    fn cmp_exact(&self, a: RawWord, b: RawWord) -> Ordering;
    fn atom_to_string(&self, raw: RawWord) -> Result<String, Error>;
    fn list_length(&self, raw: RawWord) -> Result<usize, Error>;
    fn list_get_cell(&self, raw: RawWord) -> Result<(RawWord, RawWord), Error>;
    fn list_reverse(&self, raw: RawWord) -> Result<RawWord, Error>;
    fn encode_list_raw(&self, elems: &[RawWord]) -> RawWord;
    fn map_new_raw(&self) -> RawWord;
    fn map_from_arrays_raw(&self, keys: &[RawWord], vals: &[RawWord]) -> Result<RawWord, Error>;
    fn map_size(&self, raw: RawWord) -> Result<usize, Error>;
    fn map_get_raw(&self, map: RawWord, key: RawWord) -> Result<RawWord, Error>;
    fn map_put_raw(&self, map: RawWord, key: RawWord, val: RawWord) -> Result<RawWord, Error>;
    fn map_remove_raw(&self, map: RawWord, key: RawWord) -> Result<RawWord, Error>;
    fn map_update_raw(&self, map: RawWord, key: RawWord, val: RawWord) -> Result<RawWord, Error>;
    fn map_pairs_raw(&self, map: RawWord) -> Result<Vec<(RawWord, RawWord)>, Error>;
    fn pin_binary(&self, raw: RawWord) -> Result<(&[u8], RawWord), Error>;
    fn pin_iolist(&self, raw: RawWord) -> Result<(&[u8], RawWord), Error>;
    fn make_subbinary(
        &self,
        bin_raw: RawWord,
        offset: usize,
        length: usize,
    ) -> Result<(&[u8], RawWord), Error>;
    fn bitstring_meta(&self, raw: RawWord) -> Result<(usize, usize, bool), Error>;
    fn bitstring_bit_at(&self, raw: RawWord, rel_bit: usize) -> Option<u8>;
    fn bitstring_read_u64(&self, raw: RawWord, rel_bit: usize, count: usize) -> Option<u64>;
    fn release_owned_binary(&self, owned: OwnedNifBinary) -> (&[u8], RawWord);
    fn release_owned_binary_raw(&self, owned: OwnedNifBinary) -> RawWord;
    fn alloc_bytes_raw(&self, bytes: &[u8]) -> Result<RawWord, Error>;
    fn alloc_resource_bytes_raw(&self, bytes: &[u8], resource: ColdRef) -> RawWord;
    fn encode_i64_slow(&self, v: i64) -> RawWord;
    fn decode_i64_slow(&self, raw: RawWord) -> Result<i64, Error>;
    fn encode_u64_slow(&self, v: u64) -> RawWord;
    fn decode_u64_slow(&self, raw: RawWord) -> Result<u64, Error>;
    fn encode_i128(&self, v: i128) -> RawWord;
    fn decode_i128(&self, raw: RawWord) -> Result<i128, Error>;
    fn encode_u128(&self, v: u128) -> RawWord;
    fn decode_u128(&self, raw: RawWord) -> Result<u128, Error>;
    fn encode_f64(&self, v: f64) -> RawWord;
    fn decode_f64(&self, raw: RawWord) -> Result<f64, Error>;
    fn hash_phash2(&self, raw: RawWord) -> Result<u32, Error>;
    fn hash_internal(&self, raw: RawWord, salt: u32) -> u32;
    fn is_badarg_marked(&self) -> bool;
    fn cons_raw(&self, head: RawWord, tail: RawWord) -> RawWord;
    /// `raw` as ETF of at most `max_bytes`. `atoms` is the env's own table, which
    /// numbers the atoms of `raw`, `vm_id`, and what `funs` resolves.
    fn to_etf_bytes(
        &self,
        raw: RawWord,
        atoms: &Arc<AtomTable>,
        nodes: &NodeIdentityTable,
        vm_id: &VmIdentity,
        funs: Option<ResolveLocalFunFn<'_>>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error>;
    #[cfg(feature = "big_integer")]
    fn decode_bigint_le(&self, raw: RawWord) -> Result<(bool, Vec<u8>), Error>;
    fn detach_to_slab(
        &self,
        raw: RawWord,
        atoms: &Arc<AtomTable>,
    ) -> Result<DetachedTermSlab, Error>;
    fn import_slab(&self, slab: &DetachedTermSlab) -> Result<RawWord, Error>;
    fn encode_cold_resource(&self, arc: &ColdResourceArc<runtime::CoreErasedResource>) -> RawWord;
    fn decode_cold_resource(
        &self,
        raw: RawWord,
    ) -> Result<ColdResourceArc<runtime::CoreErasedResource>, Error>;
}

pub(crate) struct BridgeHolder<'env> {
    pub(crate) bridge: BridgeEnv<'env>,
}

#[derive(Clone, Copy)]
struct RawPassthrough(RawWord);

impl dreamvm_core_bif::nif_rustler_bridge::Encoder for RawPassthrough {
    #[inline(always)]
    fn encode<'a>(&self, env: BridgeEnv<'a>) -> NifTerm<'a> {
        env.brand_raw(self.0)
    }
}

impl<'env> ErasedBridge for BridgeHolder<'env> {
    #[inline]
    fn pid_raw(&self) -> Option<RawWord> {
        self.bridge.pid().map(NifTerm::raw)
    }

    #[inline]
    fn make_ref_raw(&self) -> RawWord {
        self.bridge.make_ref().raw()
    }

    #[inline]
    fn intern_atom(&self, name: &str) -> Result<u32, Error> {
        self.bridge
            .intern_atom(name)
            .map(NifAtom::as_u32)
            .map_err(map_bridge_err)
    }

    #[inline]
    fn existing_atom(&self, name: &str) -> Option<u32> {
        self.bridge.existing_atom(name).map(NifAtom::as_u32)
    }

    #[inline]
    fn make_badarg_raw(&self) -> RawWord {
        self.bridge.make_badarg_term().raw()
    }

    #[inline]
    fn tuple2_raw(&self, a: RawWord, b: RawWord) -> RawWord {
        let terms = [self.bridge.brand_raw(a), self.bridge.brand_raw(b)];
        NifTerm::make_tuple(self.bridge, &terms).raw()
    }

    fn make_tuple_raw(&self, elems: &[RawWord]) -> RawWord {
        const INLINE: usize = 16;
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        if elems.len() <= INLINE {
            let mut buf = [self.bridge.brand_raw(RawWord::NIL); INLINE];
            for (dst, &w) in buf.iter_mut().zip(elems.iter()) {
                *dst = self.bridge.brand_raw(w);
            }
            return NifTerm::make_tuple(self.bridge, &buf[..elems.len()]).raw();
        }
        let mut terms = Vec::with_capacity(elems.len());
        for &w in elems {
            terms.push(self.bridge.brand_raw(w));
        }
        NifTerm::make_tuple(self.bridge, &terms).raw()
    }

    fn get_tuple_raw(&self, raw: RawWord) -> Result<Vec<RawWord>, Error> {
        let v = self
            .bridge
            .brand_raw(raw)
            .get_tuple()
            .map_err(map_bridge_err)?;
        Ok(v.into_iter().map(NifTerm::raw).collect())
    }

    #[inline]
    fn tuple_arity(&self, raw: RawWord) -> Result<usize, Error> {
        self.bridge
            .brand_raw(raw)
            .tuple_arity()
            .map_err(map_bridge_err)
    }

    #[inline]
    fn tuple_element_raw(&self, raw: RawWord, idx0: usize) -> Result<RawWord, Error> {
        self.bridge
            .brand_raw(raw)
            .tuple_element(idx0)
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    #[inline]
    fn boxed_term_type(&self, raw: RawWord) -> TermType {
        map_bridge_type(self.bridge.brand_raw(raw).get_type())
    }

    #[inline]
    fn raw_bridge_type(&self, raw: RawWord) -> BridgeTermType {
        self.bridge.brand_raw(raw).get_type()
    }

    #[inline]
    fn eq_exact(&self, a: RawWord, b: RawWord) -> bool {
        self.bridge.brand_raw(a).eq_exact(self.bridge.brand_raw(b))
    }

    #[inline]
    fn cmp_exact(&self, a: RawWord, b: RawWord) -> Ordering {
        self.bridge.brand_raw(a).cmp_exact(self.bridge.brand_raw(b))
    }

    #[inline]
    fn atom_to_string(&self, raw: RawWord) -> Result<String, Error> {
        self.bridge
            .brand_raw(raw)
            .atom_to_string()
            .map_err(map_bridge_err)
    }

    #[inline]
    fn list_length(&self, raw: RawWord) -> Result<usize, Error> {
        self.bridge
            .brand_raw(raw)
            .list_length()
            .map_err(map_bridge_err)
    }

    #[inline]
    fn list_get_cell(&self, raw: RawWord) -> Result<(RawWord, RawWord), Error> {
        self.bridge
            .brand_raw(raw)
            .list_get_cell()
            .map(|(h, t)| (h.raw(), t.raw()))
            .map_err(map_bridge_err)
    }

    #[inline]
    fn list_reverse(&self, raw: RawWord) -> Result<RawWord, Error> {
        self.bridge
            .brand_raw(raw)
            .list_reverse()
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    fn encode_list_raw(&self, elems: &[RawWord]) -> RawWord {
        const INLINE: usize = 16;
        if elems.is_empty() {
            return RawWord::nil();
        }
        if elems.len() <= INLINE {
            let mut buf = [RawPassthrough(RawWord::NIL); INLINE];
            for (dst, &w) in buf.iter_mut().zip(elems.iter()) {
                *dst = RawPassthrough(w);
            }
            return dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(
                &buf[..elems.len()],
                self.bridge,
            )
            .raw();
        }
        let passthrough: Vec<RawPassthrough> = elems.iter().copied().map(RawPassthrough).collect();
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(passthrough.as_slice(), self.bridge)
            .raw()
    }

    #[inline]
    fn map_new_raw(&self) -> RawWord {
        NifTerm::map_new(self.bridge).raw()
    }

    fn map_from_arrays_raw(&self, keys: &[RawWord], vals: &[RawWord]) -> Result<RawWord, Error> {
        const INLINE: usize = 32;
        if keys.len() != vals.len() {
            return Err(Error::BadArg);
        }
        if keys.len() <= INLINE {
            let nil = self.bridge.brand_raw(RawWord::NIL);
            let mut kt = [nil; INLINE];
            let mut vt = [nil; INLINE];
            for (dst, &w) in kt.iter_mut().zip(keys.iter()) {
                *dst = self.bridge.brand_raw(w);
            }
            for (dst, &w) in vt.iter_mut().zip(vals.iter()) {
                *dst = self.bridge.brand_raw(w);
            }
            return NifTerm::map_from_arrays(self.bridge, &kt[..keys.len()], &vt[..vals.len()])
                .map(NifTerm::raw)
                .map_err(map_bridge_err);
        }
        let kt: Vec<NifTerm<'env>> = keys.iter().map(|&w| self.bridge.brand_raw(w)).collect();
        let vt: Vec<NifTerm<'env>> = vals.iter().map(|&w| self.bridge.brand_raw(w)).collect();
        NifTerm::map_from_arrays(self.bridge, &kt, &vt)
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    #[inline]
    fn map_size(&self, raw: RawWord) -> Result<usize, Error> {
        self.bridge
            .brand_raw(raw)
            .map_size()
            .map_err(map_bridge_err)
    }

    #[inline]
    fn map_get_raw(&self, map: RawWord, key: RawWord) -> Result<RawWord, Error> {
        self.bridge
            .brand_raw(map)
            .map_get(RawPassthrough(key))
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    #[inline]
    fn map_put_raw(&self, map: RawWord, key: RawWord, val: RawWord) -> Result<RawWord, Error> {
        self.bridge
            .brand_raw(map)
            .map_put(RawPassthrough(key), RawPassthrough(val))
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    #[inline]
    fn map_remove_raw(&self, map: RawWord, key: RawWord) -> Result<RawWord, Error> {
        self.bridge
            .brand_raw(map)
            .map_remove(RawPassthrough(key))
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    #[inline]
    fn map_update_raw(&self, map: RawWord, key: RawWord, val: RawWord) -> Result<RawWord, Error> {
        self.bridge
            .brand_raw(map)
            .map_update(RawPassthrough(key), RawPassthrough(val))
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    fn map_pairs_raw(&self, map: RawWord) -> Result<Vec<(RawWord, RawWord)>, Error> {
        let iter = BridgeMapIterator::new(self.bridge.brand_raw(map)).ok_or(Error::BadArg)?;
        Ok(iter.map(|(k, v)| (k.raw(), v.raw())).collect())
    }

    fn pin_binary(&self, raw: RawWord) -> Result<(&[u8], RawWord), Error> {
        let b = NifBinary::from_term(self.bridge.brand_raw(raw)).map_err(map_bridge_err)?;
        Ok((b.as_slice(), b.to_term(self.bridge).raw()))
    }

    fn pin_iolist(&self, raw: RawWord) -> Result<(&[u8], RawWord), Error> {
        let b = NifBinary::from_iolist(self.bridge.brand_raw(raw)).map_err(map_bridge_err)?;
        Ok((b.as_slice(), b.to_term(self.bridge).raw()))
    }

    fn make_subbinary(
        &self,
        bin_raw: RawWord,
        offset: usize,
        length: usize,
    ) -> Result<(&[u8], RawWord), Error> {
        let parent =
            NifBinary::from_term(self.bridge.brand_raw(bin_raw)).map_err(map_bridge_err)?;
        let sub = parent
            .make_subbinary(offset, length)
            .map_err(map_bridge_err)?;
        Ok((sub.as_slice(), sub.to_term(self.bridge).raw()))
    }

    fn bitstring_meta(&self, raw: RawWord) -> Result<(usize, usize, bool), Error> {
        let bs = NifBitstring::from_term(self.bridge.brand_raw(raw)).map_err(map_bridge_err)?;
        Ok((bs.bit_len(), bs.byte_len(), bs.is_byte_aligned()))
    }

    fn bitstring_bit_at(&self, raw: RawWord, rel_bit: usize) -> Option<u8> {
        let bs = NifBitstring::from_term(self.bridge.brand_raw(raw)).ok()?;
        bs.bit_at(rel_bit)
    }

    fn bitstring_read_u64(&self, raw: RawWord, rel_bit: usize, count: usize) -> Option<u64> {
        let bs = NifBitstring::from_term(self.bridge.brand_raw(raw)).ok()?;
        bs.read_bits_u64(rel_bit, count)
    }

    fn release_owned_binary(&self, owned: OwnedNifBinary) -> (&[u8], RawWord) {
        let b = NifBinary::from_owned(owned, self.bridge);
        (b.as_slice(), b.to_term(self.bridge).raw())
    }

    fn release_owned_binary_raw(&self, owned: OwnedNifBinary) -> RawWord {
        owned.release(self.bridge).raw()
    }

    fn alloc_bytes_raw(&self, bytes: &[u8]) -> Result<RawWord, Error> {
        let mut nb = BridgeNewBinary::new(self.bridge, bytes.len()).map_err(map_bridge_err)?;
        nb.as_mut_slice().copy_from_slice(bytes);
        Ok(NifTerm::from(nb).raw())
    }

    fn alloc_resource_bytes_raw(&self, bytes: &[u8], resource: ColdRef) -> RawWord {
        let shared = Arc::new(TrackedBinBox::with_resource(bytes, resource));
        self.bridge.shared_binary(shared).raw()
    }

    fn encode_i64_slow(&self, v: i64) -> RawWord {
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(&v, self.bridge).raw()
    }

    fn decode_i64_slow(&self, raw: RawWord) -> Result<i64, Error> {
        self.bridge
            .brand_raw(raw)
            .decode::<i64>()
            .map_err(map_bridge_err)
    }

    fn encode_u64_slow(&self, v: u64) -> RawWord {
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(&v, self.bridge).raw()
    }

    fn decode_u64_slow(&self, raw: RawWord) -> Result<u64, Error> {
        self.bridge
            .brand_raw(raw)
            .decode::<u64>()
            .map_err(map_bridge_err)
    }

    fn encode_i128(&self, v: i128) -> RawWord {
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(&v, self.bridge).raw()
    }

    fn decode_i128(&self, raw: RawWord) -> Result<i128, Error> {
        self.bridge
            .brand_raw(raw)
            .decode::<i128>()
            .map_err(map_bridge_err)
    }

    fn encode_u128(&self, v: u128) -> RawWord {
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(&v, self.bridge).raw()
    }

    fn decode_u128(&self, raw: RawWord) -> Result<u128, Error> {
        self.bridge
            .brand_raw(raw)
            .decode::<u128>()
            .map_err(map_bridge_err)
    }

    fn encode_f64(&self, v: f64) -> RawWord {
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(&v, self.bridge).raw()
    }

    fn decode_f64(&self, raw: RawWord) -> Result<f64, Error> {
        self.bridge
            .brand_raw(raw)
            .decode::<f64>()
            .map_err(map_bridge_err)
    }

    fn hash_phash2(&self, raw: RawWord) -> Result<u32, Error> {
        self.bridge
            .brand_raw(raw)
            .hash_phash2()
            .map_err(map_bridge_err)
    }

    fn hash_internal(&self, raw: RawWord, salt: u32) -> u32 {
        self.bridge.brand_raw(raw).hash_internal(salt)
    }

    #[inline]
    fn is_badarg_marked(&self) -> bool {
        self.bridge.is_badarg_marked()
    }

    fn cons_raw(&self, head: RawWord, tail: RawWord) -> RawWord {
        if tail.is_nil() {
            return self.encode_list_raw(&[head]);
        }
        let tup_raw = self.tuple2_raw(head, tail);
        let probe_atoms = Arc::new(AtomTable::with_bootstrap());
        let mut slab = self
            .detach_to_slab(tup_raw, &probe_atoms)
            .expect("BridgeHolder::cons_raw detach succeeded");
        let base = slab.root.ptr_index();
        slab.root = RawWord::direct(TAG_CONS, dreamvm_core_word::SPACE_DETACHED, base + 1);
        self.import_slab(&slab)
            .expect("BridgeHolder::cons_raw import succeeded")
    }

    fn to_etf_bytes(
        &self,
        raw: RawWord,
        atoms: &Arc<AtomTable>,
        nodes: &NodeIdentityTable,
        vm_id: &VmIdentity,
        funs: Option<ResolveLocalFunFn<'_>>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let slab = self.detach_to_slab(raw, atoms)?;
        slab.with_turn_read(&[], |read, root| {
            encode_etf_v131_bounded(
                read,
                root.raw(),
                atoms,
                nodes,
                vm_id,
                EtfEncodeOpts::default(),
                funs,
                max_bytes,
            )
        })
        .map_err(map_etf_encode_err)
    }

    #[cfg(feature = "big_integer")]
    fn decode_bigint_le(&self, raw: RawWord) -> Result<(bool, Vec<u8>), Error> {
        let mut arena = DetachedArena::new();
        let saved = arena
            .save(self.bridge.brand_raw(raw))
            .map_err(map_bridge_err)?;
        let slab = arena.extract_detached(&saved).map_err(map_bridge_err)?;
        slab.with_turn_read(&[], |read, root| {
            let view = read_bigint_view(read, root).ok_or(Error::BadArg)?;
            let mut bytes = Vec::with_capacity(view.limb_count() * 8);
            for limb in view.limbs() {
                bytes.extend_from_slice(&limb.to_le_bytes());
            }
            while bytes.last() == Some(&0) {
                bytes.pop();
            }
            Ok((view.is_negative, bytes))
        })
    }

    fn detach_to_slab(
        &self,
        raw: RawWord,
        atoms: &Arc<AtomTable>,
    ) -> Result<DetachedTermSlab, Error> {
        let mut arena = DetachedArena::with_atoms(Arc::clone(atoms));
        let saved = arena
            .save(self.bridge.brand_raw(raw))
            .map_err(map_bridge_err)?;
        arena.extract_detached(&saved).map_err(map_bridge_err)
    }

    fn import_slab(&self, slab: &DetachedTermSlab) -> Result<RawWord, Error> {
        slab.copy_into_env(self.bridge)
            .map(NifTerm::raw)
            .map_err(map_bridge_err)
    }

    fn encode_cold_resource(&self, arc: &ColdResourceArc<runtime::CoreErasedResource>) -> RawWord {
        dreamvm_core_bif::nif_rustler_bridge::Encoder::encode(arc, self.bridge).raw()
    }

    fn decode_cold_resource(
        &self,
        raw: RawWord,
    ) -> Result<ColdResourceArc<runtime::CoreErasedResource>, Error> {
        self.bridge
            .brand_raw(raw)
            .decode::<ColdResourceArc<runtime::CoreErasedResource>>()
            .map_err(map_bridge_err)
    }
}

// ============================================================================
// Direct-Word Normal-Scheduler `DirectNifCallBridge` (`0` `DetachedTermSlab`)
// ============================================================================

const DIRECT_SMALL_PIN_SLOTS: usize = 64;
const DIRECT_REFC_PIN_SLOTS: usize = 16;

struct DirectSmallPinPage {
    slots: Box<[OnceLock<[u8; ON_HEAP_BIN_LIMIT]>], OriginAlloc<BinaryOrigin>>,
    next: OnceLock<Box<DirectSmallPinPage, OriginAlloc<BinaryOrigin>>>,
}

impl DirectSmallPinPage {
    fn new() -> Box<Self, OriginAlloc<BinaryOrigin>> {
        let mut vec: Vec<OnceLock<[u8; ON_HEAP_BIN_LIMIT]>, OriginAlloc<BinaryOrigin>> =
            Vec::with_capacity_in(DIRECT_SMALL_PIN_SLOTS, OriginAlloc::new());
        vec.resize_with(DIRECT_SMALL_PIN_SLOTS, OnceLock::new);
        Box::new_in(
            Self {
                slots: vec.into_boxed_slice(),
                next: OnceLock::new(),
            },
            OriginAlloc::new(),
        )
    }
}

enum DirectPinnedBytes {
    Arc(Arc<TrackedBinBox>),
    Owned(Box<[u8], OriginAlloc<BinaryOrigin>>),
}

impl DirectPinnedBytes {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Arc(a) => a.as_ref().as_ref(),
            Self::Owned(b) => b.as_ref(),
        }
    }
}

struct DirectRefcPinPage {
    slots: [OnceLock<DirectPinnedBytes>; DIRECT_REFC_PIN_SLOTS],
    next: OnceLock<Box<DirectRefcPinPage, OriginAlloc<BinaryOrigin>>>,
}

impl DirectRefcPinPage {
    fn new() -> Box<Self, OriginAlloc<BinaryOrigin>> {
        Box::new_in(
            Self {
                slots: core::array::from_fn(|_| OnceLock::new()),
                next: OnceLock::new(),
            },
            OriginAlloc::new(),
        )
    }
}

struct DirectBytePinArena {
    small_head: OnceLock<Box<DirectSmallPinPage, OriginAlloc<BinaryOrigin>>>,
    small_count: Cell<usize>,
    refc_head: OnceLock<Box<DirectRefcPinPage, OriginAlloc<BinaryOrigin>>>,
    refc_count: Cell<usize>,
}

impl DirectBytePinArena {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            small_head: OnceLock::new(),
            small_count: Cell::new(0),
            refc_head: OnceLock::new(),
            refc_count: Cell::new(0),
        }
    }

    /// Pin `len` bytes written by `fill`, which must initialize its whole
    /// destination. Small payloads land in a page slot; larger ones in one
    /// tracked allocation.
    fn pin_with(&self, len: usize, fill: impl FnOnce(&mut [u8])) -> &[u8] {
        if len <= ON_HEAP_BIN_LIMIT {
            let mut arr = [0u8; ON_HEAP_BIN_LIMIT];
            fill(&mut arr[..len]);
            return self.pin_small(arr, len);
        }
        let mut tracked: Vec<u8, OriginAlloc<BinaryOrigin>> =
            Vec::with_capacity_in(len, OriginAlloc::new());
        tracked.resize(len, 0);
        fill(&mut tracked);
        self.pin_large(DirectPinnedBytes::Owned(tracked.into_boxed_slice()))
    }

    /// Pin the first `len` bytes of `arr`; `len <= ON_HEAP_BIN_LIMIT`.
    fn pin_small(&self, arr: [u8; ON_HEAP_BIN_LIMIT], len: usize) -> &[u8] {
        let idx = self.small_count.get();
        self.small_count.set(idx + 1);
        let page_idx = idx / DIRECT_SMALL_PIN_SLOTS;
        let slot_idx = idx % DIRECT_SMALL_PIN_SLOTS;
        let mut page = self
            .small_head
            .get_or_init(DirectSmallPinPage::new)
            .as_ref();
        for _ in 0..page_idx {
            page = page.next.get_or_init(DirectSmallPinPage::new).as_ref();
        }
        &page.slots[slot_idx].get_or_init(|| arr)[..len]
    }

    fn pin_large(&self, item: DirectPinnedBytes) -> &[u8] {
        let idx = self.refc_count.get();
        self.refc_count.set(idx + 1);
        let page_idx = idx / DIRECT_REFC_PIN_SLOTS;
        let slot_idx = idx % DIRECT_REFC_PIN_SLOTS;
        let mut page = self.refc_head.get_or_init(DirectRefcPinPage::new).as_ref();
        for _ in 0..page_idx {
            page = page.next.get_or_init(DirectRefcPinPage::new).as_ref();
        }
        page.slots[slot_idx].get_or_init(|| item).as_slice()
    }
}

fn direct_pin_refc_arc<'a>(
    bins: &mut OffHeapBinTable,
    pins: &'a DirectBytePinArena,
    bin_id: u32,
    total_len: usize,
) -> Option<&'a [u8]> {
    let slot = bins.slots.get(bin_id as usize)?;
    match slot.backing.as_ref()? {
        BinBacking::Shared(arc) => {
            let cloned = Arc::clone(arc);
            let slice = pins.pin_large(DirectPinnedBytes::Arc(cloned));
            slice.get(..total_len)
        }
        BinBacking::Writable(_) => {
            let arc = bins.freeze_to_shared(bin_id, total_len)?;
            let slice = pins.pin_large(DirectPinnedBytes::Arc(arc));
            slice.get(..total_len)
        }
    }
}

/// Copy `out.len()` bytes starting at `byte_off` out of a heap binary's packed
/// data words. Callers pass `words` covering at least `byte_off + out.len()` bytes.
fn unpack_heap_bin_bytes(words: &[RawWord], byte_off: usize, out: &mut [u8]) {
    for (idx, byte) in out.iter_mut().enumerate() {
        let abs = byte_off + idx;
        *byte = (words[abs >> 3].0 >> ((abs & 7) * 8)) as u8;
    }
}

struct DirectNifCallState<'ctx, 'call, 'vm> {
    call_ctx: NifCallCtx<'ctx, 'call, 'vm>,
    badarg_marked: bool,
}

pub(crate) struct DirectNifCallBridge<'ctx, 'call, 'vm> {
    state: RefCell<DirectNifCallState<'ctx, 'call, 'vm>>,
    pins: DirectBytePinArena,
}

impl<'ctx, 'call, 'vm> DirectNifCallBridge<'ctx, 'call, 'vm> {
    #[inline]
    pub(crate) fn new(call_ctx: NifCallCtx<'ctx, 'call, 'vm>) -> Self {
        Self {
            state: RefCell::new(DirectNifCallState {
                call_ctx,
                badarg_marked: false,
            }),
            pins: DirectBytePinArena::new(),
        }
    }

    #[inline]
    fn with_bridge<R>(&self, f: impl for<'env> FnOnce(BridgeEnv<'env>) -> R) -> R {
        let mut st = self.state.borrow_mut();
        let caller_pid = st.call_ctx.caller_pid;
        let atoms = st.call_ctx.atoms;
        let resources = st.call_ctx.resources;
        let mut marked = false;
        let out = with_nif_env(
            st.call_ctx.ctx,
            atoms,
            ResourceTableRef::Shared(resources),
            caller_pid,
            |benv| {
                let r = f(benv);
                if benv.is_badarg_marked() {
                    marked = true;
                }
                r
            },
        );
        if marked {
            st.badarg_marked = true;
        }
        out
    }
}

impl ErasedBridge for DirectNifCallBridge<'_, '_, '_> {
    #[inline]
    fn pid_raw(&self) -> Option<RawWord> {
        self.state.borrow().call_ctx.caller_pid
    }

    #[inline]
    fn make_ref_raw(&self) -> RawWord {
        let id = dreamvm_core_word::alloc_ref_id();
        self.state
            .borrow_mut()
            .call_ctx
            .ctx
            .heap
            .alloc_local_ref(id)
    }

    #[inline]
    fn intern_atom(&self, name: &str) -> Result<u32, Error> {
        if name.chars().count() > 255 {
            return Err(Error::BadArg);
        }
        self.state
            .borrow()
            .call_ctx
            .atoms
            .try_intern(name)
            .map_err(|_| Error::RaiseAtom("system_limit"))
    }

    #[inline]
    fn existing_atom(&self, name: &str) -> Option<u32> {
        if name.chars().count() > 255 {
            return None;
        }
        self.state.borrow().call_ctx.atoms.lookup(name)
    }

    #[inline]
    fn make_badarg_raw(&self) -> RawWord {
        self.state.borrow_mut().badarg_marked = true;
        RawWord::NON_VALUE
    }

    #[inline]
    fn is_badarg_marked(&self) -> bool {
        self.state.borrow().badarg_marked
    }

    #[inline]
    fn tuple2_raw(&self, a: RawWord, b: RawWord) -> RawWord {
        self.state.borrow_mut().call_ctx.ctx.heap.alloc_tuple2(a, b)
    }

    #[inline]
    fn make_tuple_raw(&self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        self.state.borrow_mut().call_ctx.ctx.heap.alloc_tuple(elems)
    }

    fn get_tuple_raw(&self, raw: RawWord) -> Result<Vec<RawWord>, Error> {
        self.with_bridge(|benv| {
            let v = benv.brand_raw(raw).get_tuple().map_err(map_bridge_err)?;
            Ok(v.into_iter().map(NifTerm::raw).collect())
        })
    }

    #[inline]
    fn tuple_arity(&self, raw: RawWord) -> Result<usize, Error> {
        self.with_bridge(|benv| benv.brand_raw(raw).tuple_arity().map_err(map_bridge_err))
    }

    #[inline]
    fn tuple_element_raw(&self, raw: RawWord, idx0: usize) -> Result<RawWord, Error> {
        self.with_bridge(|benv| {
            benv.brand_raw(raw)
                .tuple_element(idx0)
                .map(NifTerm::raw)
                .map_err(map_bridge_err)
        })
    }

    #[inline]
    fn boxed_term_type(&self, raw: RawWord) -> TermType {
        map_bridge_type(self.raw_bridge_type(raw))
    }

    #[inline]
    fn raw_bridge_type(&self, raw: RawWord) -> BridgeTermType {
        self.with_bridge(|benv| benv.brand_raw(raw).get_type())
    }

    #[inline]
    fn eq_exact(&self, a: RawWord, b: RawWord) -> bool {
        self.with_bridge(|benv| benv.brand_raw(a).eq_exact(benv.brand_raw(b)))
    }

    #[inline]
    fn cmp_exact(&self, a: RawWord, b: RawWord) -> Ordering {
        self.with_bridge(|benv| benv.brand_raw(a).cmp_exact(benv.brand_raw(b)))
    }

    #[inline]
    fn atom_to_string(&self, raw: RawWord) -> Result<String, Error> {
        let id = raw.as_atom().ok_or(Error::BadArg)?;
        self.state
            .borrow()
            .call_ctx
            .atoms
            .resolve(id)
            .ok_or(Error::BadArg)
    }

    #[inline]
    fn list_length(&self, raw: RawWord) -> Result<usize, Error> {
        self.with_bridge(|benv| benv.brand_raw(raw).list_length().map_err(map_bridge_err))
    }

    #[inline]
    fn list_get_cell(&self, raw: RawWord) -> Result<(RawWord, RawWord), Error> {
        let st = self.state.borrow();
        let pair = st
            .call_ctx
            .ctx
            .heap
            .object_tail(raw, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(Error::BadArg)?;
        Ok((pair[0], pair[1]))
    }

    #[inline]
    fn list_reverse(&self, raw: RawWord) -> Result<RawWord, Error> {
        self.with_bridge(|benv| {
            benv.brand_raw(raw)
                .list_reverse()
                .map(NifTerm::raw)
                .map_err(map_bridge_err)
        })
    }

    #[inline]
    fn cons_raw(&self, head: RawWord, tail: RawWord) -> RawWord {
        self.state
            .borrow_mut()
            .call_ctx
            .ctx
            .heap
            .alloc_cons(head, tail)
    }

    fn encode_list_raw(&self, elems: &[RawWord]) -> RawWord {
        let mut st = self.state.borrow_mut();
        let mut acc = RawWord::nil();
        for &w in elems.iter().rev() {
            acc = st.call_ctx.ctx.heap.alloc_cons(w, acc);
        }
        acc
    }

    #[inline]
    fn map_new_raw(&self) -> RawWord {
        self.with_bridge(|benv| NifTerm::map_new(benv).raw())
    }

    fn map_from_arrays_raw(&self, keys: &[RawWord], vals: &[RawWord]) -> Result<RawWord, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.map_from_arrays_raw(keys, vals))
    }

    #[inline]
    fn map_size(&self, raw: RawWord) -> Result<usize, Error> {
        self.with_bridge(|benv| benv.brand_raw(raw).map_size().map_err(map_bridge_err))
    }

    #[inline]
    fn map_get_raw(&self, map: RawWord, key: RawWord) -> Result<RawWord, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.map_get_raw(map, key))
    }

    #[inline]
    fn map_put_raw(&self, map: RawWord, key: RawWord, val: RawWord) -> Result<RawWord, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.map_put_raw(map, key, val))
    }

    #[inline]
    fn map_remove_raw(&self, map: RawWord, key: RawWord) -> Result<RawWord, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.map_remove_raw(map, key))
    }

    #[inline]
    fn map_update_raw(&self, map: RawWord, key: RawWord, val: RawWord) -> Result<RawWord, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.map_update_raw(map, key, val))
    }

    fn map_pairs_raw(&self, map: RawWord) -> Result<Vec<(RawWord, RawWord)>, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.map_pairs_raw(map))
    }

    fn pin_binary(&self, raw: RawWord) -> Result<(&[u8], RawWord), Error> {
        enum FastBin<'a> {
            Pinned(&'a [u8]),
            NeedBitShift,
        }
        let fast: FastBin<'_> = {
            let mut st = self.state.borrow_mut();
            let heap = &mut st.call_ctx.ctx.heap;
            let tail = heap.object_tail(raw, TAG_BOXED).ok_or(Error::BadArg)?;
            let hdr = tail.first().ok_or(Error::BadArg)?.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_HEAP_BIN => {
                    let len = RawWord::header_payload(hdr);
                    let data_words = len.div_ceil(8);
                    let words = tail.get(1..1 + data_words).ok_or(Error::BadArg)?;
                    FastBin::Pinned(
                        self.pins
                            .pin_with(len, |out| unpack_heap_bin_bytes(words, 0, out)),
                    )
                }
                HDR_REFC_BIN => {
                    let len = RawWord::header_payload(hdr);
                    let bin_id = tail.get(1).ok_or(Error::BadArg)?.0 as u32;
                    let _ = tail;
                    let slice = direct_pin_refc_arc(heap.bins, &self.pins, bin_id, len)
                        .ok_or(Error::BadArg)?;
                    FastBin::Pinned(slice)
                }
                HDR_SUB_BIN => {
                    let sub = tail.get(..4).ok_or(Error::BadArg)?;
                    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                    if bit_len_rem != 0 {
                        return Err(Error::BadArg);
                    }
                    let orig = sub[1];
                    let byte_off = sub[2].0 as usize;
                    let byte_len = sub[3].0 as usize;
                    if bit_off_rem == 0 {
                        let orig_tail = heap.object_tail(orig, TAG_BOXED).ok_or(Error::BadArg)?;
                        let orig_hdr = orig_tail.first().ok_or(Error::BadArg)?.0;
                        match orig_hdr & HDR_SUBTAG_MASK {
                            HDR_REFC_BIN => {
                                let total = RawWord::header_payload(orig_hdr);
                                let end = byte_off.checked_add(byte_len).ok_or(Error::BadArg)?;
                                if end > total {
                                    return Err(Error::BadArg);
                                }
                                let bin_id = orig_tail.get(1).ok_or(Error::BadArg)?.0 as u32;
                                let _ = orig_tail;
                                let _ = tail;
                                let full =
                                    direct_pin_refc_arc(heap.bins, &self.pins, bin_id, total)
                                        .ok_or(Error::BadArg)?;
                                FastBin::Pinned(full.get(byte_off..end).ok_or(Error::BadArg)?)
                            }
                            HDR_HEAP_BIN => {
                                let total = RawWord::header_payload(orig_hdr);
                                let end = byte_off.checked_add(byte_len).ok_or(Error::BadArg)?;
                                if end > total {
                                    return Err(Error::BadArg);
                                }
                                let data_words = total.div_ceil(8);
                                let words =
                                    orig_tail.get(1..1 + data_words).ok_or(Error::BadArg)?;
                                FastBin::Pinned(self.pins.pin_with(byte_len, |out| {
                                    unpack_heap_bin_bytes(words, byte_off, out);
                                }))
                            }
                            _ => return Err(Error::BadArg),
                        }
                    } else {
                        FastBin::NeedBitShift
                    }
                }
                _ => return Err(Error::BadArg),
            }
        };
        match fast {
            FastBin::Pinned(slice) => Ok((slice, raw)),
            FastBin::NeedBitShift => self.with_bridge(|benv| {
                let b = NifBinary::from_term(benv.brand_raw(raw)).map_err(map_bridge_err)?;
                let bytes = b.as_slice();
                let pinned = self
                    .pins
                    .pin_with(bytes.len(), |out| out.copy_from_slice(bytes));
                Ok((pinned, b.to_term(benv).raw()))
            }),
        }
    }

    fn pin_iolist(&self, raw: RawWord) -> Result<(&[u8], RawWord), Error> {
        let bin_raw: RawWord = self.with_bridge(|benv| {
            let b = NifBinary::from_iolist(benv.brand_raw(raw)).map_err(map_bridge_err)?;
            Ok::<_, Error>(b.to_term(benv).raw())
        })?;
        self.pin_binary(bin_raw)
    }

    fn make_subbinary(
        &self,
        bin_raw: RawWord,
        offset: usize,
        length: usize,
    ) -> Result<(&[u8], RawWord), Error> {
        // Reject a bad range before pinning, so a refused call retains no parent bytes.
        let end = offset.checked_add(length).ok_or(Error::BadArg)?;
        let bit_off = offset.checked_mul(8).ok_or(Error::BadArg)?;
        let bit_len = length.checked_mul(8).ok_or(Error::BadArg)?;
        let (_, parent_len, _) = self.bitstring_meta(bin_raw)?;
        if end > parent_len {
            return Err(Error::BadArg);
        }
        let (parent_bytes, pinned_raw) = self.pin_binary(bin_raw)?;
        let sub_raw = {
            let mut st = self.state.borrow_mut();
            extract_otp_bitstring_raw(&mut st.call_ctx.ctx.heap, pinned_raw, bit_off, bit_len)
                .map_err(|_| Error::BadArg)?
        };
        Ok((parent_bytes.get(offset..end).ok_or(Error::BadArg)?, sub_raw))
    }

    fn bitstring_meta(&self, raw: RawWord) -> Result<(usize, usize, bool), Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.bitstring_meta(raw))
    }

    fn bitstring_bit_at(&self, raw: RawWord, rel_bit: usize) -> Option<u8> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.bitstring_bit_at(raw, rel_bit))
    }

    fn bitstring_read_u64(&self, raw: RawWord, rel_bit: usize, count: usize) -> Option<u64> {
        self.with_bridge(|benv| {
            BridgeHolder { bridge: benv }.bitstring_read_u64(raw, rel_bit, count)
        })
    }

    fn release_owned_binary(&self, owned: OwnedNifBinary) -> (&[u8], RawWord) {
        self.pin_binary(self.release_owned_binary_raw(owned))
            .expect("released OwnedNifBinary is a valid binary")
    }

    fn release_owned_binary_raw(&self, owned: OwnedNifBinary) -> RawWord {
        self.with_bridge(|benv| owned.release(benv).raw())
    }

    fn alloc_bytes_raw(&self, bytes: &[u8]) -> Result<RawWord, Error> {
        if bytes.len() <= ON_HEAP_BIN_LIMIT {
            return Ok(alloc_binary_raw(
                &mut self.state.borrow_mut().call_ctx.ctx.heap,
                bytes,
            ));
        }
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.alloc_bytes_raw(bytes))
    }

    fn alloc_resource_bytes_raw(&self, bytes: &[u8], resource: ColdRef) -> RawWord {
        let shared = Arc::new(TrackedBinBox::with_resource(bytes, resource));
        self.with_bridge(|benv| benv.shared_binary(shared).raw())
    }

    fn encode_i64_slow(&self, v: i64) -> RawWord {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.encode_i64_slow(v))
    }

    fn decode_i64_slow(&self, raw: RawWord) -> Result<i64, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.decode_i64_slow(raw))
    }

    fn encode_u64_slow(&self, v: u64) -> RawWord {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.encode_u64_slow(v))
    }

    fn decode_u64_slow(&self, raw: RawWord) -> Result<u64, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.decode_u64_slow(raw))
    }

    fn encode_i128(&self, v: i128) -> RawWord {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.encode_i128(v))
    }

    fn decode_i128(&self, raw: RawWord) -> Result<i128, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.decode_i128(raw))
    }

    fn encode_u128(&self, v: u128) -> RawWord {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.encode_u128(v))
    }

    fn decode_u128(&self, raw: RawWord) -> Result<u128, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.decode_u128(raw))
    }

    fn encode_f64(&self, v: f64) -> RawWord {
        if v.is_finite() {
            return self.state.borrow_mut().call_ctx.ctx.heap.alloc_float(v);
        }
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.encode_f64(v))
    }

    fn decode_f64(&self, raw: RawWord) -> Result<f64, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.decode_f64(raw))
    }

    fn hash_phash2(&self, raw: RawWord) -> Result<u32, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.hash_phash2(raw))
    }

    fn hash_internal(&self, raw: RawWord, salt: u32) -> u32 {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.hash_internal(raw, salt))
    }

    fn to_etf_bytes(
        &self,
        raw: RawWord,
        atoms: &Arc<AtomTable>,
        nodes: &NodeIdentityTable,
        vm_id: &VmIdentity,
        funs: Option<ResolveLocalFunFn<'_>>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let st = self.state.borrow();
        let heap = &st.call_ctx.ctx.heap;
        if heap.overflow.is_none() {
            let spaces = [&heap.young[..heap.young_top], heap.old, heap.lit, &[]];
            let read = TurnRead::new(spaces, heap.bins);
            return encode_etf_v131_bounded(
                &read,
                raw,
                atoms,
                nodes,
                vm_id,
                EtfEncodeOpts::default(),
                funs,
                max_bytes,
            )
            .map_err(map_etf_encode_err);
        }
        let slab = DetachedTermSlab::from_heap(heap, raw).map_err(|_| Error::BadArg)?;
        slab.with_turn_read(&[], |read, root| {
            encode_etf_v131_bounded(
                read,
                root.raw(),
                atoms,
                nodes,
                vm_id,
                EtfEncodeOpts::default(),
                funs,
                max_bytes,
            )
        })
        .map_err(map_etf_encode_err)
    }

    #[cfg(feature = "big_integer")]
    fn decode_bigint_le(&self, raw: RawWord) -> Result<(bool, Vec<u8>), Error> {
        let st = self.state.borrow();
        let tail = st
            .call_ctx
            .ctx
            .heap
            .object_tail(raw, TAG_BOXED)
            .ok_or(Error::BadArg)?;
        let hdr = tail.first().ok_or(Error::BadArg)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return Err(Error::BadArg);
        }
        let limb_count = RawWord::header_payload(hdr);
        if limb_count == 0 {
            return Err(Error::BadArg);
        }
        let limbs = tail.get(1..1 + limb_count).ok_or(Error::BadArg)?;
        if limbs.last().is_none_or(|w| w.0 == 0) {
            return Err(Error::BadArg);
        }
        let is_negative = RawWord::big_int_is_negative(hdr);
        let mut bytes = Vec::with_capacity(limb_count * 8);
        for limb in limbs {
            bytes.extend_from_slice(&limb.0.to_le_bytes());
        }
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        Ok((is_negative, bytes))
    }

    fn detach_to_slab(
        &self,
        raw: RawWord,
        _atoms: &Arc<AtomTable>,
    ) -> Result<DetachedTermSlab, Error> {
        let st = self.state.borrow();
        DetachedTermSlab::from_heap(&st.call_ctx.ctx.heap, raw).map_err(|_| Error::BadArg)
    }

    fn import_slab(&self, slab: &DetachedTermSlab) -> Result<RawWord, Error> {
        let mut st = self.state.borrow_mut();
        slab.copy_into_heap(&mut st.call_ctx.ctx.heap)
            .map_err(|_| Error::RaiseAtom("system_limit"))
    }

    fn encode_cold_resource(&self, arc: &ColdResourceArc<runtime::CoreErasedResource>) -> RawWord {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.encode_cold_resource(arc))
    }

    fn decode_cold_resource(
        &self,
        raw: RawWord,
    ) -> Result<ColdResourceArc<runtime::CoreErasedResource>, Error> {
        self.with_bridge(|benv| BridgeHolder { bridge: benv }.decode_cold_resource(raw))
    }
}

pub(crate) struct CoreEnvFrame<'a> {
    pub(crate) bridge: &'a dyn ErasedBridge,
    pub(crate) atoms: &'a Arc<AtomTable>,
    pub(crate) arc_pins: CoreArcPinArena,
    pub(crate) ctx: runtime::CoreCallContext<'a>,
    /// Set when an infallible encoder was refused by an admission limit (a full atom
    /// table or the binary ceiling), so the call lowers to `system_limit`, not `badarg`.
    pub(crate) system_limit_refused: Cell<bool>,
    /// Keeps `'a` invariant (and `CoreEnvFrame` `!Sync`) with zero runtime cost.
    pub(crate) _brand: core::marker::PhantomData<Cell<&'a ()>>,
}

/// Zero-staging `8 B` `Copy` Rustler call environment.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct CoreEnv<'a>(pub(crate) &'a CoreEnvFrame<'a>);
pub use self::CoreEnv as Env;

const _: () = assert!(core::mem::size_of::<Env<'static>>() == 8);

impl<'other> PartialEq<Env<'other>> for Env<'_> {
    #[inline]
    fn eq(&self, other: &Env<'other>) -> bool {
        core::ptr::eq(
            self.0 as *const CoreEnvFrame<'_> as *const (),
            other.0 as *const CoreEnvFrame<'_> as *const (),
        )
    }
}

impl Eq for Env<'_> {}

impl fmt::Debug for Env<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Env").field(&(self.0 as *const _)).finish()
    }
}

/// Failure returned by [`Env::send`] when the destination process is dead or foreign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreSendError;
pub use self::CoreSendError as SendError;

/// Failure returned by [`Env::register`] when resource registration fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreResourceInitError;
pub use self::CoreResourceInitError as ResourceInitError;

impl<'a> Env<'a> {
    /// Return the pid of the process executing this NIF call.
    ///
    /// # Panics
    ///
    /// Panics when this environment has no calling process (for example inside
    /// a process-independent resource destructor or monitor callback).
    #[inline]
    pub fn pid(self) -> LocalPid {
        let domain_id = self.0.ctx.domain_id;
        let raw = self
            .0
            .ctx
            .caller_pid
            .or_else(|| self.0.bridge.pid_raw())
            .expect("Rustler Env::pid requires a process-bound NIF call");
        LocalPid { raw, domain_id }
    }

    /// Check whether `pid` names a live local process in this VM.
    #[inline]
    pub fn is_process_alive(self, pid: LocalPid) -> bool {
        let ctx = &self.0.ctx;
        if pid.domain_id != ctx.domain_id {
            return false;
        }
        if let Some(host) = ctx.host {
            return host.is_process_alive(pid.raw);
        }
        if let Some(domain) = ctx.domain {
            return domain.is_pid_alive(pid.raw);
        }
        false
    }

    /// Mint a fresh VM-local reference in this environment.
    #[inline]
    pub fn make_ref(self) -> Reference<'a> {
        let raw = self.0.bridge.make_ref_raw();
        Reference(Term { env: self, raw })
    }

    /// Resolve a local pid or a registered process name.
    ///
    /// # Panics
    ///
    /// Panics if `name_or_pid` encodes a remote pid, matching Rustler `0.37.4`.
    pub fn whereis_pid(self, name_or_pid: impl Encoder) -> Option<LocalPid> {
        let term = name_or_pid.encode(self);
        if term.is_pid() {
            return Some(
                term.decode::<LocalPid>()
                    .expect("whereis_pid encountered a non-local pid"),
            );
        }
        let atom = term.decode::<Atom>().ok()?;
        let ctx = &self.0.ctx;
        let pid_raw = if let Some(host) = ctx.host {
            let p = host.whereis_name(atom.as_str())?;
            if !host.is_process_alive(p) {
                return None;
            }
            p
        } else {
            let domain = ctx.domain?;
            let p = domain.whereis_name(atom.as_str())?;
            if !domain.is_pid_alive(p) {
                return None;
            }
            p
        };
        Some(LocalPid {
            raw: pid_raw,
            domain_id: ctx.domain_id,
        })
    }

    /// Send an encoded message to a live local process in this VM.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when `pid` belongs to another VM, when the target
    /// process is no longer alive, or when delivery is rejected.
    ///
    /// # Panics
    ///
    /// Panics when `self` has no send capability attached.
    pub fn send(self, pid: &LocalPid, message: impl Encoder) -> Result<(), SendError> {
        let ctx = &self.0.ctx;
        assert!(
            ctx.host.is_some() || ctx.domain.is_some(),
            "Rustler Env::send requires an admitted NIF, load, or resource-callback environment"
        );
        if pid.domain_id != ctx.domain_id {
            return Err(SendError);
        }
        let term = message.encode(self);
        // A message the encoder refused is not a value: the call fails as it
        // records, and nothing is sent. A compound message has a valid outer
        // word around a refused element, so the recorded refusal is checked too.
        if term.raw == RawWord::NON_VALUE
            || self.0.system_limit_refused.get()
            || self.0.bridge.is_badarg_marked()
        {
            return Err(SendError);
        }
        let slab = self
            .0
            .bridge
            .detach_to_slab(term.raw, self.0.atoms)
            .map_err(|_| SendError)?;
        if let Some(host) = ctx.host {
            if host.send_slab(pid.raw, slab) {
                return Ok(());
            }
            return Err(SendError);
        }
        if let Some(domain) = ctx.domain
            && domain.send_from_callback(pid.raw, slab)
        {
            return Ok(());
        }
        Err(SendError)
    }

    /// Decode the first ETF v131 term in `data` without admitting new atoms (`safe = true`).
    pub fn binary_to_term(self, data: &[u8]) -> Option<(Term<'a>, usize)> {
        self.decode_etf_impl(data, true)
    }

    /// Decode the first ETF v131 term in `data`, admitting new atoms (`safe = false`).
    ///
    /// # Safety
    ///
    /// The caller must trust the atom vocabulary carried by `data`. Newly
    /// interned atoms remain in the VM's atom table for the lifetime of the VM.
    #[allow(unsafe_code)]
    pub unsafe fn binary_to_term_trusted(self, data: &[u8]) -> Option<(Term<'a>, usize)> {
        self.decode_etf_impl(data, false)
    }

    /// The term codec of the VM this env belongs to, when it belongs to one.
    fn vm_codec(self) -> Option<&'a runtime::VmTermCodec> {
        self.0.ctx.domain?.vm_codec.get()
    }

    /// The node table and identity this env's VM names pids, ports and references
    /// with, as its BIFs do. An env outside a VM gets an unnamed node of its own.
    fn etf_identity(self) -> (Arc<NodeIdentityTable>, VmIdentity) {
        let nodes = self.vm_codec().map_or_else(
            || Arc::new(NodeIdentityTable::new()),
            |codec| Arc::clone(&codec.nodes),
        );
        let (name, creation) = nodes
            .local()
            .unwrap_or_else(|| ("nonode@nohost".to_owned(), 0));
        let vm_id = VmIdentity::new(self.0.atoms, &name, creation);
        (nodes, vm_id)
    }

    fn decode_etf_impl(self, data: &[u8], safe: bool) -> Option<(Term<'a>, usize)> {
        // Reject compressed ETF (`131, 80`) to match Rustler 0.37.4 `enif_binary_to_term`.
        if data.len() >= 2 && data[0] == 131 && data[1] == 80 {
            return None;
        }
        let (nodes, vm_id) = self.etf_identity();
        // `LOCAL_EXT` verifies against this node's incarnation, as `binary_to_term/1` does.
        let opts = CoreBinaryToTermOpts {
            safe,
            used: true,
            local_hash_seed: Some(local_hash_seed(vm_id.creation)),
            ..CoreBinaryToTermOpts::default()
        };
        let domain = self.0.ctx.domain;
        let ctx = EtfContext {
            atoms: self.0.atoms,
            nodes: &nodes,
            local_id: &vm_id,
            cold_table: domain.map(|d| d.table.as_ref()),
        };
        // A safe decode names only active export entries of the VM this env belongs to;
        // a trusted one makes a stub entry there for any other export.
        let (etf_slab, consumed) = binary_to_term_to_detached_with_exports(
            data,
            ctx,
            opts,
            self.vm_codec().map(|codec| {
                if safe {
                    ExportEntries::Active(codec.active_export.as_ref())
                } else {
                    ExportEntries::MakeStub(codec.make_export_stub.as_ref())
                }
            }),
        )
        .ok()?;
        let mut converted = Self::empty_detached_slab(self.0.atoms);
        converted.words = etf_slab.words;
        converted.bins = etf_slab.bins;
        converted.cold_refs = etf_slab.cold_refs;
        converted.root = etf_slab.root;
        let raw = self.0.bridge.import_slab(&converted).ok()?;
        Some((Term { env: self, raw }, consumed))
    }

    fn empty_detached_slab(atoms: &Arc<AtomTable>) -> DetachedTermSlab {
        let mut arena = DetachedArena::with_atoms(Arc::clone(atoms));
        let saved = arena
            .run(|b| b.save(NifTerm::list_new_empty(b)))
            .expect("empty nil save succeeds");
        arena
            .extract_detached(&saved)
            .expect("empty nil extract succeeds")
    }

    /// Register resource type `T` during an `init!` module-load transaction.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceInitError`] when called outside a module-load callback
    /// or when `T` has already been registered in the same transaction.
    pub fn register<T: Resource>(self) -> Result<(), ResourceInitError> {
        let staging = self.0.ctx.staging.as_ref().ok_or(ResourceInitError)?;
        staging.borrow_mut().register_type::<T>()
    }

    /// Monitor a live local process on behalf of `resource`.
    pub fn monitor<T: Resource>(
        self,
        resource: &ResourceArc<T>,
        pid: &LocalPid,
    ) -> Option<Monitor> {
        resource.monitor_in_env(self, pid)
    }

    /// Remove an active process monitor created by `resource`.
    pub fn demonitor<T: Resource>(self, resource: &ResourceArc<T>, monitor: &Monitor) -> bool {
        resource.demonitor_in_env(self, monitor)
    }

    /// Build `{error, reason}` in `self`.
    #[inline]
    pub fn error_tuple(self, reason: impl Encoder) -> Term<'a> {
        let r = reason.encode(self);
        let raw = self.0.bridge.tuple2_raw(RawWord::atom(ATOM_ERROR), r.raw);
        Term { env: self, raw }
    }

    /// Build `{ok, value}` in `self`.
    #[inline]
    pub fn ok_tuple(self, value: impl Encoder) -> Term<'a> {
        let v = value.encode(self);
        let raw = self.0.bridge.tuple2_raw(RawWord::atom(ATOM_OK), v.raw);
        Term { env: self, raw }
    }

    #[inline]
    pub(crate) fn consume_timeslice(self, percent: i32) -> bool {
        let ctx = &self.0.ctx;
        if ctx.is_dirty {
            return false;
        }
        let clamped = percent.clamp(1, 100) as u32;
        if let Some(host) = ctx.host {
            host.consume_timeslice_percent(clamped)
        } else {
            false
        }
    }

    #[cfg(feature = "big_integer")]
    #[inline]
    pub(crate) fn make_badarg_term(self) -> Term<'a> {
        let raw = self.0.bridge.make_badarg_raw();
        Term { env: self, raw }
    }

    /// Fails the call for a refusal of `err`: as `system_limit` for an admission
    /// refusal and as `badarg` otherwise.
    #[cold]
    pub(crate) fn note_refusal(self, err: &Error) {
        if matches!(err, Error::RaiseAtom("system_limit")) {
            self.0.system_limit_refused.set(true);
        }
        self.0.bridge.make_badarg_raw();
    }

    /// The term an infallible encoder returns when the bridge refused it with `err`.
    /// It is not a value: the call fails, and the term must not be used or sent.
    #[cold]
    pub(crate) fn make_refused_term(self, err: &Error) -> Term<'a> {
        self.note_refusal(err);
        Term {
            env: self,
            raw: RawWord::NON_VALUE,
        }
    }

    /// Copy `bytes` into a new binary, or refuse the call as `system_limit` when the
    /// binary ceiling rejects it.
    pub(crate) fn make_bytes_term(self, bytes: &[u8]) -> Term<'a> {
        match self.try_bytes_term(bytes) {
            Ok(term) => term,
            Err(err) => self.make_refused_term(&err),
        }
    }

    /// [`Self::make_bytes_term`] for a caller with an error channel: the refusal is
    /// still recorded against the call, and returned instead of a placeholder term.
    pub(crate) fn try_bytes_term(self, bytes: &[u8]) -> Result<Term<'a>, Error> {
        match self.0.bridge.alloc_bytes_raw(bytes) {
            Ok(raw) => Ok(Term { env: self, raw }),
            Err(err) => {
                self.note_refusal(&err);
                Err(err)
            }
        }
    }
}

// ============================================================================
// `16 B Copy` `Term<'a>`
// ============================================================================

/// Zero-staging `16 B` `Copy` Rustler term handle `(Env<'a>, RawWord)`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CoreTerm<'a> {
    pub(crate) env: Env<'a>,
    pub(crate) raw: RawWord,
}
pub use self::CoreTerm as Term;

const _: () = assert!(core::mem::size_of::<Term<'static>>() == 16);

impl RefUnwindSafe for Term<'_> {}

impl fmt::Debug for Term<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Term({:?}, 0x{:016x})", self.get_type(), self.raw.0)
    }
}

impl PartialEq for Term<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if self.env != other.env {
            return false;
        }
        if is_immediate_word(self.raw) && is_immediate_word(other.raw) {
            return self.raw == other.raw;
        }
        self.env.0.bridge.eq_exact(self.raw, other.raw)
    }
}

impl Eq for Term<'_> {}

impl PartialOrd for Term<'_> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Term<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        assert!(
            self.env == other.env,
            "cannot compare Terms from distinct Envs"
        );
        self.env.0.bridge.cmp_exact(self.raw, other.raw)
    }
}

impl Hash for Term<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.hash_internal(0));
    }
}

impl<'a> Term<'a> {
    /// Return the call environment owning this term handle.
    #[inline(always)]
    pub const fn get_env(self) -> Env<'a> {
        self.env
    }

    /// Return the underlying `RawWord` carried by this term handle.
    #[inline(always)]
    pub const fn raw(self) -> RawWord {
        self.raw
    }

    /// Rebrand this term handle to `env` when both refer to the same call frame.
    ///
    /// # Panics
    ///
    /// Panics when `env` belongs to a different NIF call frame.
    #[inline]
    pub fn in_env<'to>(&self, env: Env<'to>) -> Term<'to> {
        assert!(
            self.env == env,
            "rustler::core_rustler::Term::in_env requires the term's own call environment"
        );
        Term { env, raw: self.raw }
    }

    /// Decode this term via [`Decoder`].
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] produced by `T::decode`.
    #[inline]
    pub fn decode<T: Decoder<'a>>(self) -> NifResult<T> {
        T::decode(self)
    }

    /// Classify this term's dynamic BEAM shape without borrowing heap state for immediates.
    #[inline]
    pub fn get_type(self) -> TermType {
        let w = self.raw.0;
        let tag = w & TAG_MASK;
        if tag == 0 {
            return TermType::Integer;
        }
        if tag == TAG_IMM_BITS {
            return match w & IMM_BYTE_MASK {
                IMM_NIL_TAG => TermType::List,
                IMM_EMPTY_TUPLE_TAG => TermType::Tuple,
                IMM_ATOM_TAG => TermType::Atom,
                IMM_PID_TAG => TermType::Pid,
                IMM_PORT_TAG => TermType::Port,
                _ => TermType::Unknown,
            };
        }
        if is_cons_word(self.raw) {
            return TermType::List;
        }
        if is_tuple_word(self.raw) {
            return TermType::Tuple;
        }
        self.env.0.bridge.boxed_term_type(self.raw)
    }

    /// Return `true` when `self` is an atom.
    #[inline(always)]
    pub fn is_atom(self) -> bool {
        self.get_type() == TermType::Atom
    }

    /// Return `true` when `self` is a byte-aligned binary.
    #[inline(always)]
    pub fn is_binary(self) -> bool {
        !is_immediate_word(self.raw)
            && !is_cons_word(self.raw)
            && !is_tuple_word(self.raw)
            && self.env.0.bridge.raw_bridge_type(self.raw) == BridgeTermType::Binary
    }

    /// Return `true` when `self` is a binary or bitstring.
    #[inline(always)]
    pub fn is_bitstring(self) -> bool {
        !is_immediate_word(self.raw)
            && !is_cons_word(self.raw)
            && !is_tuple_word(self.raw)
            && matches!(
                self.env.0.bridge.raw_bridge_type(self.raw),
                BridgeTermType::Binary | BridgeTermType::Bitstring
            )
    }

    /// Return `true` when `self` is `[]`.
    #[inline(always)]
    pub fn is_empty_list(self) -> bool {
        self.raw.is_nil()
    }

    /// Return `true` when `self` is a fun.
    #[inline(always)]
    pub fn is_fun(self) -> bool {
        self.get_type() == TermType::Fun
    }

    /// Return `true` when `self` is a list cell or `[]`.
    #[inline(always)]
    pub fn is_list(self) -> bool {
        self.get_type() == TermType::List
    }

    /// Return `true` when `self` is a map.
    #[inline(always)]
    pub fn is_map(self) -> bool {
        self.get_type() == TermType::Map
    }

    /// Return `true` when `self` is an integer or float.
    #[inline(always)]
    pub fn is_number(self) -> bool {
        matches!(self.get_type(), TermType::Integer | TermType::Float)
    }

    /// Return `true` when `self` is a pid.
    #[inline(always)]
    pub fn is_pid(self) -> bool {
        self.get_type() == TermType::Pid
    }

    /// Return `true` when `self` is a port.
    #[inline(always)]
    pub fn is_port(self) -> bool {
        self.get_type() == TermType::Port
    }

    /// Return `true` when `self` is a reference.
    #[inline(always)]
    pub fn is_ref(self) -> bool {
        self.get_type() == TermType::Ref
    }

    /// Return `true` when `self` is a tuple.
    #[inline(always)]
    pub fn is_tuple(self) -> bool {
        self.get_type() == TermType::Tuple
    }

    /// Return `true` when `self` is a float.
    #[inline(always)]
    pub fn is_float(self) -> bool {
        self.get_type() == TermType::Float
    }

    /// Return `true` when `self` is an integer.
    #[inline(always)]
    pub fn is_integer(self) -> bool {
        self.get_type() == TermType::Integer
    }

    /// Decode an atom term's UTF-8 string name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a valid atom.
    #[inline]
    pub fn atom_to_string(self) -> NifResult<String> {
        self.env.0.bridge.atom_to_string(self.raw)
    }

    /// Borrow a registered Rustler resource of type `T` for the duration of `'a`.
    pub fn try_get_resource<T: Resource>(&self) -> Option<&'a T> {
        let cold = self.env.0.bridge.decode_cold_resource(self.raw).ok()?;
        let ctx = &self.env.0.ctx;
        if cold.domain_id != ctx.domain_id
            || !ctx
                .domain
                .is_some_and(|d| d.is_current_type_instance(&cold))
        {
            return None;
        }
        let pinned = self.env.0.arc_pins.pin_any(Arc::clone(&cold.payload));
        T::dev_reborrow_verified(pinned, &cold.layout)
    }

    /// Serialize `self` into an ETF v131 [`OwnedBinary`] with zero `erly_etf::Term` AST staging.
    ///
    /// # Panics
    ///
    /// Panics, as Rustler does, if ETF serialization or buffer allocation fails:
    ///
    /// - the encoding would exceed the NIF binary ceiling, which is refused
    ///   before the encoding is built; or
    /// - the term holds a local closure, and this env has no VM with a code
    ///   server to resolve it, or that VM has no lambda entry for it. Purged code
    ///   keeps its lambda entries.
    ///
    /// # Round trips
    ///
    /// `binary_to_term/1` accepts less than this function writes (64 MiB by
    /// default), so a larger encoding does not decode there.
    pub fn to_binary(self) -> OwnedBinary {
        let frame = self.env.0;
        let (nodes, vm_id) = self.env.etf_identity();
        let funs = self
            .env
            .vm_codec()
            .and_then(|codec| codec.local_funs.as_deref())
            .map(|vm| CallerLocalFuns {
                vm,
                // A resource callback has no calling process.
                caller: frame.ctx.caller_pid.unwrap_or(RawWord::pid(0, 0)),
            });
        let bytes = frame
            .bridge
            .to_etf_bytes(
                self.raw,
                frame.atoms,
                &nodes,
                &vm_id,
                funs.as_ref().map(|funs| funs as _),
                MAX_NIF_BINARY_BYTES,
            )
            .expect("Term::to_binary ETF v131 encode succeeded");
        OwnedBinary::from_slice(&bytes).expect("OwnedBinary within MAX_NIF_BINARY_BYTES")
    }

    /// Compute portable 27-bit `erlang:phash2/1` directly over heap words.
    ///
    /// # Panics
    ///
    /// Panics if the term contains an invalid heap reference.
    #[inline]
    pub fn hash_phash2(&self) -> u32 {
        self.env
            .0
            .bridge
            .hash_phash2(self.raw)
            .expect("Term::hash_phash2 succeeded")
    }

    /// Compute VM-local salted hash.
    #[inline]
    pub fn hash_internal(&self, salt: u32) -> u32 {
        self.env.0.bridge.hash_internal(self.raw, salt)
    }

    /// Construct an empty list `[]` in `env`.
    #[inline(always)]
    pub const fn list_new_empty(env: Env<'a>) -> Self {
        Self {
            env,
            raw: RawWord::nil(),
        }
    }

    /// Return the length of a proper list.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a proper list.
    #[inline]
    pub fn list_length(self) -> NifResult<usize> {
        self.env.0.bridge.list_length(self.raw)
    }

    /// Split a non-empty list cell into `(head, tail)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a cons cell.
    #[inline]
    pub fn list_get_cell(self) -> NifResult<(Self, Self)> {
        let (h, t) = self.env.0.bridge.list_get_cell(self.raw)?;
        Ok((
            Self {
                env: self.env,
                raw: h,
            },
            Self {
                env: self.env,
                raw: t,
            },
        ))
    }

    /// Reverse a proper list in `self`'s environment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a proper list.
    #[inline]
    pub fn list_reverse(self) -> NifResult<Self> {
        let raw = self.env.0.bridge.list_reverse(self.raw)?;
        Ok(Self { env: self.env, raw })
    }

    /// Prepend one encoded `head` onto `self`, permitting either a proper or improper tail.
    pub fn list_prepend(self, head: impl Encoder) -> Self {
        let env = self.env;
        let h_raw = head.encode(env).raw;
        let t_raw = self.in_env(env).raw;
        Self {
            env,
            raw: env.0.bridge.cons_raw(h_raw, t_raw),
        }
    }

    /// Convert `self` into a [`ListIterator`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is neither a list cell nor `[]`.
    #[inline]
    pub fn into_list_iterator(self) -> NifResult<ListIterator<'a>> {
        ListIterator::new(self).ok_or(Error::BadArg)
    }

    /// Construct an empty map `%{}` in `env`.
    #[inline]
    pub fn map_new(env: Env<'a>) -> Self {
        Self {
            env,
            raw: env.0.bridge.map_new_raw(),
        }
    }

    /// Construct a map from parallel key and value slices, rejecting duplicate keys.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if lengths differ or duplicate keys exist.
    pub fn map_from_arrays(
        env: Env<'a>,
        keys: &[impl Encoder],
        vals: &[impl Encoder],
    ) -> NifResult<Self> {
        const INLINE: usize = 32;
        if keys.len() != vals.len() {
            return Err(Error::BadArg);
        }
        if keys.len() <= INLINE {
            let mut kr = [RawWord::NIL; INLINE];
            let mut vr = [RawWord::NIL; INLINE];
            for (i, (k, v)) in keys.iter().zip(vals.iter()).enumerate() {
                kr[i] = k.encode(env).raw;
                vr[i] = v.encode(env).raw;
            }
            let raw = env
                .0
                .bridge
                .map_from_arrays_raw(&kr[..keys.len()], &vr[..vals.len()])?;
            return Ok(Self { env, raw });
        }
        let mut kr = Vec::with_capacity(keys.len());
        let mut vr = Vec::with_capacity(vals.len());
        for (k, v) in keys.iter().zip(vals.iter()) {
            kr.push(k.encode(env).raw);
            vr.push(v.encode(env).raw);
        }
        let raw = env.0.bridge.map_from_arrays_raw(&kr, &vr)?;
        Ok(Self { env, raw })
    }

    /// Construct a map from parallel [`Term`] slices, rejecting duplicate keys.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if lengths differ or duplicate keys exist.
    pub fn map_from_term_arrays(
        env: Env<'a>,
        keys: &[Term<'a>],
        vals: &[Term<'a>],
    ) -> NifResult<Self> {
        Self::map_from_arrays(env, keys, vals)
    }

    /// Construct a map from `(key, value)` pairs, rejecting duplicate keys.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if duplicate keys exist.
    pub fn map_from_pairs(env: Env<'a>, pairs: &[(impl Encoder, impl Encoder)]) -> NifResult<Self> {
        const INLINE: usize = 32;
        if pairs.len() <= INLINE {
            let mut kr = [RawWord::NIL; INLINE];
            let mut vr = [RawWord::NIL; INLINE];
            for (i, (k, v)) in pairs.iter().enumerate() {
                kr[i] = k.encode(env).raw;
                vr[i] = v.encode(env).raw;
            }
            let raw = env
                .0
                .bridge
                .map_from_arrays_raw(&kr[..pairs.len()], &vr[..pairs.len()])?;
            return Ok(Self { env, raw });
        }
        let mut kr = Vec::with_capacity(pairs.len());
        let mut vr = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            kr.push(k.encode(env).raw);
            vr.push(v.encode(env).raw);
        }
        let raw = env.0.bridge.map_from_arrays_raw(&kr, &vr)?;
        Ok(Self { env, raw })
    }

    /// Return the number of entries in a map.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a map.
    #[inline]
    pub fn map_size(self) -> NifResult<usize> {
        self.env.0.bridge.map_size(self.raw)
    }

    /// Look up `key` in a map by exact equality (`=:=`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a map or `key` is absent.
    #[inline]
    pub fn map_get(self, key: impl Encoder) -> NifResult<Self> {
        let k = key.encode(self.env);
        let raw = self.env.0.bridge.map_get_raw(self.raw, k.raw)?;
        Ok(Self { env: self.env, raw })
    }

    /// Insert or overwrite `key => value` in a map.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a map.
    #[inline]
    pub fn map_put(self, key: impl Encoder, value: impl Encoder) -> NifResult<Self> {
        let k = key.encode(self.env);
        let v = value.encode(self.env);
        let raw = self.env.0.bridge.map_put_raw(self.raw, k.raw, v.raw)?;
        Ok(Self { env: self.env, raw })
    }

    /// Remove `key` from a map if present.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a map.
    #[inline]
    pub fn map_remove(self, key: impl Encoder) -> NifResult<Self> {
        let k = key.encode(self.env);
        let raw = self.env.0.bridge.map_remove_raw(self.raw, k.raw)?;
        Ok(Self { env: self.env, raw })
    }

    /// Update an existing `key` in a map.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a map or `key` is absent.
    #[inline]
    pub fn map_update(self, key: impl Encoder, new_value: impl Encoder) -> NifResult<Self> {
        let k = key.encode(self.env);
        let v = new_value.encode(self.env);
        let raw = self.env.0.bridge.map_update_raw(self.raw, k.raw, v.raw)?;
        Ok(Self { env: self.env, raw })
    }

    /// Convert `self` into a [`MapIterator`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a map.
    #[inline]
    pub fn into_map_iterator(self) -> NifResult<MapIterator<'a>> {
        MapIterator::new(self).ok_or(Error::BadArg)
    }

    /// Inspect `self` as a borrowed [`Binary`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a byte-aligned binary.
    #[inline]
    pub fn into_binary(self) -> NifResult<Binary<'a>> {
        Binary::from_term(self)
    }

    /// Inspect `self` as a binary or flatten byte iodata into a [`Binary`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is neither a binary nor valid iodata.
    #[inline]
    pub fn decode_as_binary(self) -> NifResult<Binary<'a>> {
        if self.is_binary() {
            Binary::from_term(self)
        } else {
            Binary::from_iolist(self)
        }
    }

    /// Inspect `self` as a bit-level [`Bitstring`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `self` is not a binary or bitstring.
    #[inline]
    pub fn into_bitstring(self) -> NifResult<Bitstring<'a>> {
        Bitstring::from_term(self)
    }
}

// ============================================================================
// `TermType`, `Error`, `NifResult`, `Return`, `ErlOption`, `Truthy`
// ============================================================================

/// Rustler `0.37.4` dynamic term classification (`nif_version_2_15`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoreTermType {
    /// Atom term.
    Atom,
    /// Binary or bitstring (`ERL_NIF_TERM_TYPE_BITSTRING`).
    Binary,
    /// Local or external fun.
    Fun,
    /// List cell or empty list `[]`.
    List,
    /// FlatMap (`<= 32`) or HAMT (`> 32`) map.
    Map,
    /// Small or arbitrary-precision integer.
    Integer,
    /// IEEE-754 finite float.
    Float,
    /// Local or external pid.
    Pid,
    /// Local or external port.
    Port,
    /// Ordinary or cold-handle reference.
    Ref,
    /// Tuple (including `{}`).
    Tuple,
    /// Unclassified internal header.
    Unknown,
}
pub use self::CoreTermType as TermType;

/// Rustler `0.37.4` NIF error signaling return vs raise outcomes.
pub enum CoreError {
    /// Raise `error:badarg`.
    BadArg,
    /// Return the bare atom `name` as a normal value.
    Atom(&'static str),
    /// Raise `error:<name>`.
    RaiseAtom(&'static str),
    /// Raise `error:<encoded term>`.
    RaiseTerm(Box<dyn Encoder>),
    /// Return `{error, <encoded term>}` as a normal value.
    Term(Box<dyn Encoder>),
}
pub use self::CoreError as Error;

impl fmt::Debug for Error {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadArg => write!(fmt, "{{error, badarg}}"),
            Self::Atom(v) => write!(fmt, "{{error, {v}}}"),
            Self::RaiseAtom(v) => write!(fmt, "throw({v})"),
            Self::RaiseTerm(_) => write!(fmt, "throw(<term>)"),
            Self::Term(_) => write!(fmt, "{{error, {{:error, <term>}}}}"),
        }
    }
}

/// Standard Rustler NIF result alias.
pub type NifResult<T> = Result<T, Error>;

/// Pre-encoded NIF return or semantic [`Error`].
pub enum CoreReturn<'a> {
    /// Return `Term<'a>` directly.
    Term(Term<'a>),
    /// Apply semantic [`Error`] handling in the active call `Env`.
    Error(Error),
}
pub use self::CoreReturn as Return;

/// Erlang option wrapper encoding `None` as `:undefined`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CoreErlOption<T>(
    /// Wrapped optional value.
    pub Option<T>,
);
pub use self::CoreErlOption as ErlOption;

impl<T> ErlOption<T> {
    /// Wrap `Some(value)`.
    #[inline(always)]
    pub const fn some(value: T) -> Self {
        Self(Some(value))
    }

    /// Construct `ErlOption(None)` (`:undefined`).
    #[inline(always)]
    pub const fn none() -> Self {
        Self(None)
    }
}

impl<T> From<Option<T>> for ErlOption<T> {
    #[inline(always)]
    fn from(value: Option<T>) -> Self {
        Self(value)
    }
}

impl<T> From<ErlOption<T>> for Option<T> {
    #[inline(always)]
    fn from(value: ErlOption<T>) -> Self {
        value.0
    }
}

impl<T> AsRef<Option<T>> for ErlOption<T> {
    #[inline(always)]
    fn as_ref(&self) -> &Option<T> {
        &self.0
    }
}

impl<T> AsMut<Option<T>> for ErlOption<T> {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut Option<T> {
        &mut self.0
    }
}

impl<T> Deref for ErlOption<T> {
    type Target = Option<T>;

    #[inline(always)]
    fn deref(&self) -> &Option<T> {
        &self.0
    }
}

impl<T> DerefMut for ErlOption<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Option<T> {
        &mut self.0
    }
}

impl<T: PartialEq> PartialEq<Option<T>> for ErlOption<T> {
    #[inline]
    fn eq(&self, other: &Option<T>) -> bool {
        &self.0 == other
    }
}

impl<T: PartialEq> PartialEq<ErlOption<T>> for Option<T> {
    #[inline]
    fn eq(&self, other: &ErlOption<T>) -> bool {
        self == &other.0
    }
}

impl<T: PartialOrd> PartialOrd<Option<T>> for ErlOption<T> {
    #[inline]
    fn partial_cmp(&self, other: &Option<T>) -> Option<Ordering> {
        self.0.partial_cmp(other)
    }
}

impl<T: PartialOrd> PartialOrd<ErlOption<T>> for Option<T> {
    #[inline]
    fn partial_cmp(&self, other: &ErlOption<T>) -> Option<Ordering> {
        self.partial_cmp(&other.0)
    }
}

/// Elixir truthiness wrapper (`false` and `nil` decode to `false`, everything else to `true`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CoreTruthy(
    /// Decoded Elixir truthiness boolean.
    pub bool,
);
pub use self::CoreTruthy as Truthy;

// ============================================================================
// `ListIterator<'a>` & `MapIterator<'a>`
// ============================================================================

/// Iterator over a BEAM list's elements, read from its cons cells in place.
///
/// As in Rustler, [`Iterator::next`] panics on an improper tail;
/// [`ListIterator::next_checked`] returns [`Error::BadArg`] instead.
pub struct CoreListIterator<'a> {
    env: Env<'a>,
    cursor: RawWord,
}
pub use self::CoreListIterator as ListIterator;

impl<'a> ListIterator<'a> {
    /// Create a list iterator if `term` is a list cell or `[]`.
    #[inline]
    pub fn new(term: Term<'a>) -> Option<Self> {
        term.is_list().then_some(Self {
            env: term.env,
            cursor: term.raw,
        })
    }

    /// Step the list without panicking on an improper tail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if an improper tail is encountered.
    pub fn next_checked(&mut self) -> NifResult<Option<Term<'a>>> {
        if self.cursor.is_nil() {
            return Ok(None);
        }
        let (head, tail) = self.env.0.bridge.list_get_cell(self.cursor)?;
        self.cursor = tail;
        Ok(Some(Term {
            env: self.env,
            raw: head,
        }))
    }
}

impl<'a> Iterator for ListIterator<'a> {
    type Item = Term<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.next_checked() {
            Ok(item) => item,
            Err(_) => panic!("list iterator found improper list"),
        }
    }
}

/// Double-ended iterator over a `FlatMap` or `HAMT` map.
pub struct CoreMapIterator<'a> {
    env: Env<'a>,
    pairs: std::collections::VecDeque<(RawWord, RawWord)>,
}
pub use self::CoreMapIterator as MapIterator;

impl<'a> MapIterator<'a> {
    /// Create a map iterator if `map` is a BEAM map.
    pub fn new(map: Term<'a>) -> Option<Self> {
        let pairs = map.env.0.bridge.map_pairs_raw(map.raw).ok()?;
        Some(Self {
            env: map.env,
            pairs: pairs.into(),
        })
    }
}

impl<'a> Iterator for MapIterator<'a> {
    type Item = (Term<'a>, Term<'a>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.pairs.pop_front().map(|(k, v)| {
            (
                Term {
                    env: self.env,
                    raw: k,
                },
                Term {
                    env: self.env,
                    raw: v,
                },
            )
        })
    }
}

impl DoubleEndedIterator for MapIterator<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.pairs.pop_back().map(|(k, v)| {
            (
                Term {
                    env: self.env,
                    raw: k,
                },
                Term {
                    env: self.env,
                    raw: v,
                },
            )
        })
    }
}

// ============================================================================
// Zero-Copy `Binary<'a>`, `Bitstring<'a>`, `OwnedBinary`, & `NewBinary<'a>`
// ============================================================================

/// Borrowed BEAM binary (`RefcBin` borrowed zero-copy; `HeapBin` pinned in `CallPinArena`).
#[derive(Clone, Copy)]
pub struct CoreBinary<'a> {
    bytes: &'a [u8],
    term: Term<'a>,
}
pub use self::CoreBinary as Binary;

impl<'a> Binary<'a> {
    /// Inspect `term` as a byte-aligned binary (`0` byte copies for `RefcBin`s).
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `term` is not a byte-aligned binary.
    #[inline]
    pub fn from_term(term: Term<'a>) -> NifResult<Self> {
        let (bytes, raw) = term.env.0.bridge.pin_binary(term.raw)?;
        Ok(Self {
            bytes,
            term: Term { env: term.env, raw },
        })
    }

    /// Flatten byte iodata into a call-scoped [`Binary`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] for invalid iodata and `Error::RaiseAtom("system_limit")`
    /// when the flattened size would exceed 256 MiB; returned from a NIF, the latter raises.
    #[inline]
    pub fn from_iolist(term: Term<'a>) -> NifResult<Self> {
        let (bytes, raw) = term.env.0.bridge.pin_iolist(term.raw)?;
        Ok(Self {
            bytes,
            term: Term { env: term.env, raw },
        })
    }

    /// Transfer an [`OwnedBinary`] into `env` without copying `> 64 B` buffers.
    #[inline]
    pub fn from_owned(owned: OwnedBinary, env: Env<'a>) -> Self {
        let (bytes, raw) = env.0.bridge.release_owned_binary(owned.0);
        Self {
            bytes,
            term: Term { env, raw },
        }
    }

    /// Copy this borrowed binary into a mutable [`OwnedBinary`].
    #[inline]
    pub fn to_owned(&self) -> Option<OwnedBinary> {
        OwnedBinary::from_slice(self.bytes)
    }

    /// Return this binary as a [`Term`] in `env`.
    ///
    /// # Panics
    ///
    /// Panics when `env` belongs to a different call frame.
    #[inline]
    pub fn to_term<'other>(&self, env: Env<'other>) -> Term<'other> {
        self.term.in_env(env)
    }

    /// Return the borrowed byte slice tied to `'a`.
    #[inline(always)]
    pub const fn as_slice(&self) -> &'a [u8] {
        self.bytes
    }

    /// Create a binary that views `offset..offset + length` of this binary.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `offset + length` exceeds `self.len()`.
    #[inline]
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Self> {
        // Check the range against the bytes this binary already holds, before either
        // bridge pins a parent view, so a refused range retains nothing.
        let end = offset.checked_add(length).ok_or(Error::BadArg)?;
        if end > self.bytes.len() {
            return Err(Error::BadArg);
        }
        let (bytes, raw) = self
            .term
            .env
            .0
            .bridge
            .make_subbinary(self.term.raw, offset, length)?;
        Ok(Self {
            bytes,
            term: Term {
                env: self.term.env,
                raw,
            },
        })
    }
}

impl<'a> From<Binary<'a>> for Term<'a> {
    #[inline(always)]
    fn from(b: Binary<'a>) -> Self {
        b.term
    }
}

impl Deref for Binary<'_> {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        self.bytes
    }
}

impl std::borrow::Borrow<[u8]> for Binary<'_> {
    #[inline(always)]
    fn borrow(&self) -> &[u8] {
        self.bytes
    }
}

impl PartialEq for Binary<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for Binary<'_> {}

impl Hash for Binary<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bytes.hash(state);
    }
}

impl fmt::Debug for Binary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Binary")
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// Bit-level BEAM bitstring view supporting arbitrary `bit_len % 8 != 0`.
#[derive(Clone, Copy)]
pub struct CoreBitstring<'a> {
    term: Term<'a>,
    bit_len: usize,
    byte_len: usize,
    byte_aligned: bool,
}
pub use self::CoreBitstring as Bitstring;

impl<'a> Bitstring<'a> {
    /// Inspect `term` as a [`Bitstring`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `term` is neither a binary nor a bitstring.
    pub fn from_term(term: Term<'a>) -> NifResult<Self> {
        let (bit_len, byte_len, byte_aligned) = term.env.0.bridge.bitstring_meta(term.raw)?;
        Ok(Self {
            term,
            bit_len,
            byte_len,
            byte_aligned,
        })
    }

    /// Total bit length.
    #[inline(always)]
    pub const fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Rounded-up byte length (`bit_len.div_ceil(8)`).
    #[inline(always)]
    pub const fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Return `true` when `bit_len % 8 == 0`.
    #[inline(always)]
    pub const fn is_byte_aligned(&self) -> bool {
        self.byte_aligned
    }

    /// Read single bit (`0` or `1`) at `rel_bit`.
    #[inline]
    pub fn bit_at(&self, rel_bit: usize) -> Option<u8> {
        self.term
            .env
            .0
            .bridge
            .bitstring_bit_at(self.term.raw, rel_bit)
    }

    /// Read `count <= 64` big-endian bits starting at `rel_bit`.
    #[inline]
    pub fn read_bits_u64(&self, rel_bit: usize, count: usize) -> Option<u64> {
        self.term
            .env
            .0
            .bridge
            .bitstring_read_u64(self.term.raw, rel_bit, count)
    }

    /// Convert to [`Binary`] if byte-aligned.
    #[inline]
    pub fn as_binary(&self) -> Option<Binary<'a>> {
        Binary::from_term(self.term).ok()
    }

    /// Rebrand as [`Term`] in `env`.
    ///
    /// # Panics
    ///
    /// Panics if `env` is a different call frame.
    #[inline]
    pub fn to_term<'b>(&self, env: Env<'b>) -> Term<'b> {
        self.term.in_env(env)
    }
}

/// Independently owned mutable binary tracked under `OriginAlloc<Binary>`.
///
/// Calling [`OwnedBinary::release`] transfers `> 64 B` buffers directly into
/// `OffHeapBinTable` (`HDR_REFC_BIN`) with **zero `.to_vec()` byte copies**.
pub struct OwnedBinary(pub(crate) OwnedNifBinary);
pub use self::OwnedBinary as CoreOwnedBinary;

impl OwnedBinary {
    /// Allocate a zero-initialized `OwnedBinary` of `size` bytes.
    ///
    /// Returns `None` when `size` exceeds the `256 MiB` binary ceiling or the
    /// buffer cannot be allocated.
    #[inline]
    pub fn new(size: usize) -> Option<Self> {
        OwnedNifBinary::new(size).map(Self)
    }

    /// Copy `src` into a fresh `OwnedBinary`.
    ///
    /// Returns `None` when `src` exceeds the `256 MiB` binary ceiling or the
    /// buffer cannot be allocated.
    #[inline]
    pub fn from_unowned(src: &Binary<'_>) -> Option<Self> {
        OwnedNifBinary::from_slice(src.as_slice()).map(Self)
    }

    pub(crate) fn from_slice(bytes: &[u8]) -> Option<Self> {
        OwnedNifBinary::from_slice(bytes).map(Self)
    }

    /// Borrow immutable slice.
    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }

    /// Borrow mutable slice.
    #[inline(always)]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.0.as_mut_slice()
    }

    /// Resize in place (`new` bytes zero-filled), returning `false` on limit/allocation failure.
    #[inline]
    pub fn realloc(&mut self, size: usize) -> bool {
        self.0.realloc(size)
    }

    /// Resize in place, or allocate a fresh binary and copy the overlapping
    /// prefix when in-place reallocation fails.
    ///
    /// # Panics
    ///
    /// Panics if a fresh allocation of `size` bytes fails (for example, when
    /// `size` exceeds the `256 MiB` NIF binary ceiling).
    #[inline]
    pub fn realloc_or_copy(&mut self, size: usize) {
        self.realloc_or_copy_with(size, Self::realloc);
    }

    fn realloc_or_copy_with(
        &mut self,
        size: usize,
        try_realloc: impl FnOnce(&mut Self, usize) -> bool,
    ) {
        if !try_realloc(self, size) {
            let mut new_bin =
                Self::new(size).expect("OwnedBinary::realloc_or_copy allocation failed");
            let copy_len = self.as_slice().len().min(size);
            new_bin.as_mut_slice()[..copy_len].copy_from_slice(&self.as_slice()[..copy_len]);
            *self = new_bin;
        }
    }

    /// Release ownership directly into `env` (`0` byte copies for `> 64 B` `RefcBin`s).
    #[inline]
    pub fn release<'a>(self, env: Env<'a>) -> Binary<'a> {
        Binary::from_owned(self, env)
    }
}

impl Deref for OwnedBinary {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl DerefMut for OwnedBinary {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.0.as_mut_slice()
    }
}

impl std::borrow::Borrow<[u8]> for OwnedBinary {
    #[inline(always)]
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::borrow::BorrowMut<[u8]> for OwnedBinary {
    #[inline(always)]
    fn borrow_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

/// The most bytes `FromIterator` reserves up front on an iterator's upper bound
/// alone. A bound is a promise of at most, not of that many, so what it asks for
/// beyond this is left to the growth below, which follows the bytes received.
const MAX_COLLECT_RESERVE: usize = 1 << 20;

/// The capacity to start collecting with: the lower bound, which the iterator
/// guarantees, or the upper bound up to [`MAX_COLLECT_RESERVE`].
fn collect_initial_capacity(lower: usize, upper: Option<usize>) -> usize {
    lower.max(upper.unwrap_or(0).min(MAX_COLLECT_RESERVE))
}

/// The capacity after a full binary of `len` bytes receives another byte: half
/// again, but never past the NIF binary ceiling that `len + 1` bytes may reach.
fn collect_grown_capacity(len: usize) -> usize {
    (len + len / 2 + 1).min(MAX_NIF_BINARY_BYTES)
}

/// Collects bytes into a binary, growing by half again as bytes arrive and
/// shrinking to the bytes received, as Rustler 0.37.4 does. Where Rustler
/// reserves the iterator's whole upper bound, this reserves at most
/// 1 MiB beyond the lower bound, so a loose bound cannot refuse a collection
/// whose actual length is within the ceiling.
///
/// # Panics
///
/// Panics when the binary cannot be allocated or the bytes received pass the NIF
/// binary ceiling, matching Rustler's `"Allocation failed"` behaviour.
impl FromIterator<u8> for OwnedBinary {
    fn from_iter<T: IntoIterator<Item = u8>>(iter: T) -> Self {
        let mut iter = iter.into_iter();
        let (lower, upper) = iter.size_hint();
        let mut bin = Self::new(collect_initial_capacity(lower, upper)).expect("Allocation failed");
        let mut len = 0;
        loop {
            match iter.next() {
                None => {
                    if bin.len() != len {
                        bin.realloc_or_copy(len);
                    }
                    return bin;
                }
                Some(byte) => {
                    assert!(len < MAX_NIF_BINARY_BYTES, "Allocation failed");
                    if bin.len() <= len {
                        bin.realloc_or_copy(collect_grown_capacity(len));
                    }
                    bin.as_mut_slice()[len] = byte;
                    len += 1;
                }
            }
        }
    }
}

impl PartialEq for OwnedBinary {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for OwnedBinary {}

impl PartialEq<Binary<'_>> for OwnedBinary {
    #[inline]
    fn eq(&self, other: &Binary<'_>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<OwnedBinary> for Binary<'_> {
    #[inline]
    fn eq(&self, other: &OwnedBinary) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Hash for OwnedBinary {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl fmt::Debug for OwnedBinary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedBinary")
            .field("len", &self.len())
            .finish()
    }
}

/// Call-scoped mutable binary builder.
///
/// The bytes are written into one tracked owned buffer. Converting the builder
/// into a [`Binary`] or [`Term`] publishes them as a heap binary when they fit
/// in 64 bytes and otherwise moves the buffer into a reference-counted binary
/// without copying.
pub struct NewBinary<'a> {
    env: Env<'a>,
    owned: OwnedNifBinary,
}
pub use self::NewBinary as CoreNewBinary;

impl<'a> NewBinary<'a> {
    /// Allocate a zero-filled mutable binary builder in `env`.
    ///
    /// # Panics
    ///
    /// Panics if `size` exceeds the `256 MiB` binary ceiling or the buffer
    /// cannot be allocated.
    #[inline]
    pub fn new(env: Env<'a>, size: usize) -> Self {
        let owned = OwnedNifBinary::new(size)
            .expect("NewBinary::new exceeded the binary ceiling or could not allocate");
        Self { env, owned }
    }

    /// Borrow immutable slice.
    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        self.owned.as_slice()
    }

    /// Borrow mutable slice.
    #[inline(always)]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.owned.as_mut_slice()
    }
}

impl Deref for NewBinary<'_> {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl DerefMut for NewBinary<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl<'a> From<NewBinary<'a>> for Binary<'a> {
    #[inline]
    fn from(nb: NewBinary<'a>) -> Self {
        let (bytes, raw) = nb.env.0.bridge.release_owned_binary(nb.owned);
        Binary {
            bytes,
            term: Term { env: nb.env, raw },
        }
    }
}

impl<'a> From<NewBinary<'a>> for Term<'a> {
    /// Publish the builder as a term without pinning a byte view.
    #[inline]
    fn from(nb: NewBinary<'a>) -> Self {
        Term {
            env: nb.env,
            raw: nb.env.0.bridge.release_owned_binary_raw(nb.owned),
        }
    }
}

// ============================================================================
// `Atom`, `LocalPid`, `Reference<'a>`, `Monitor`, & `ResourceArc<T>`
// ============================================================================

/// Canonical Rustler atom wrapping [`erly_symbols::Atom`].
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CoreAtom(pub(crate) erly_symbols::Atom);
pub use self::CoreAtom as Atom;

impl Atom {
    #[doc(hidden)]
    pub fn __from_macro_name(name: &str) -> Self {
        let mut codepoints = 0usize;
        for ch in name.chars() {
            codepoints += 1;
            if codepoints > 255 || u32::from(ch) > u32::from(u8::MAX) {
                panic!("rustler::core_rustler::atoms!: bad atom string");
            }
        }
        erly_symbols::Atom::from_utf8(name.as_bytes())
            .map(Self)
            .expect("rustler::core_rustler::atoms!: bad atom string")
    }

    /// Return the atom's UTF-8 string slice.
    #[inline(always)]
    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Decode `term` as an [`Atom`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when `term` is not an atom.
    #[inline]
    pub fn from_term(term: Term<'_>) -> NifResult<Self> {
        dreamvm_core_word::erly_bridge::resolve_erly_atom(term.env.0.atoms, term.raw)
            .map(Self)
            .map_err(|_| Error::BadArg)
    }

    /// Encode this atom into `env`.
    #[inline]
    pub fn to_term<'a>(self, env: Env<'a>) -> Term<'a> {
        self.encode(env)
    }

    /// Intern a Latin-1 atom (`<= 255` bytes) in `env`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if `bytes.len() > 255`.
    pub fn from_bytes(env: Env<'_>, bytes: &[u8]) -> NifResult<Self> {
        let atom = erly_symbols::Atom::from_latin1(bytes).map_err(|_| Error::BadArg)?;
        env.0.bridge.intern_atom(atom.as_str())?;
        Ok(Self(atom))
    }

    /// Probe an existing Latin-1 atom (`<= 255` bytes) without interning it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if `bytes.len() > 255`.
    pub fn try_from_bytes(env: Env<'_>, bytes: &[u8]) -> NifResult<Option<Self>> {
        if bytes.len() > 255 {
            return Err(Error::BadArg);
        }
        // ASCII names are probed borrowed; the atom is built only on a hit.
        if bytes.is_ascii()
            && let Ok(name) = core::str::from_utf8(bytes)
        {
            return env
                .0
                .bridge
                .existing_atom(name)
                .map(|_| erly_symbols::Atom::from_utf8(bytes).map(Self))
                .transpose()
                .map_err(|_| Error::BadArg);
        }
        let atom = erly_symbols::Atom::from_latin1(bytes).map_err(|_| Error::BadArg)?;
        Ok(env
            .0
            .bridge
            .existing_atom(atom.as_str())
            .map(|_| Self(atom)))
    }

    /// Intern a Latin-1 string (`<= 255` codepoints, each `<= U+00FF`) in `env`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] if `name` exceeds 255 codepoints or contains non-Latin-1 chars.
    pub fn from_str(env: Env<'_>, name: &str) -> NifResult<Self> {
        // 255 Latin-1 codepoints take at most 510 UTF-8 bytes.
        if name.len() > 510 || name.chars().any(|ch| u32::from(ch) > u32::from(u8::MAX)) {
            return Err(Error::BadArg);
        }
        // Interning enforces the 255-codepoint limit.
        env.0.bridge.intern_atom(name)?;
        erly_symbols::Atom::try_from(name)
            .map(Self)
            .map_err(|_| Error::BadArg)
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rendered = String::new();
        erly_symbols::push_atom_name(&mut rendered, self.as_str());
        f.write_str(&rendered)
    }
}

impl PartialEq<Term<'_>> for Atom {
    #[inline]
    fn eq(&self, other: &Term<'_>) -> bool {
        let Some(id) = other.raw.as_atom() else {
            return false;
        };
        other.env.0.atoms.with_read_slice(|slice| {
            slice
                .get(id as usize)
                .is_some_and(|s| s.as_str() == self.0.as_str())
        })
    }
}

/// Generate cached [`Atom`] accessors for `core_rustler` derives and NIFs.
#[macro_export]
macro_rules! core_atoms {
    {
        $(
            $( #[$attr:meta] )*
            $name:ident $( = $str:expr )?
        ),* $(,)?
    } => {
        #[allow(non_snake_case, dead_code)]
        struct CoreRustlerAtoms {
            $( $name: $crate::core_rustler::Atom ),*
        }
        impl CoreRustlerAtoms {
            fn get() -> &'static Self {
                use ::std::sync::OnceLock;
                static ATOMS: OnceLock<CoreRustlerAtoms> = OnceLock::new();
                ATOMS.get_or_init(|| CoreRustlerAtoms {
                    $( $name: $crate::core_atoms!(@make $name $( = $str )?) ),*
                })
            }
        }
        $(
            $( #[$attr] )*
            pub fn $name() -> $crate::core_rustler::Atom {
                CoreRustlerAtoms::get().$name.clone()
            }
        )*
    };
    (@make $name:ident) => { $crate::core_atoms!(@make $name = ::core::stringify!($name)) };
    (@make $name:ident = $str:expr) => {{
        let name: &str = $str;
        $crate::core_rustler::Atom::__from_macro_name(name)
    }};
}

pub use crate::core_atoms as atoms;

/// VM-scoped local process identifier (`RawWord` immediate pid + VM `domain_id`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LocalPid {
    pub(crate) raw: RawWord,
    pub(crate) domain_id: u64,
}
pub use self::LocalPid as CoreLocalPid;

impl PartialOrd for CoreLocalPid {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CoreLocalPid {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        (self.domain_id, self.raw.0).cmp(&(other.domain_id, other.raw.0))
    }
}

impl LocalPid {
    /// Construct a `LocalPid` bound to `domain_id`.
    ///
    /// # Panics
    ///
    /// Panics if `raw` is not an immediate local pid word.
    #[inline]
    pub fn from_raw_in_domain(raw: RawWord, domain_id: u64) -> Self {
        assert!(
            raw.as_pid().is_some(),
            "LocalPid requires an immediate local pid RawWord"
        );
        Self { raw, domain_id }
    }

    /// Return the underlying immediate `RawWord`.
    #[inline(always)]
    pub const fn raw(&self) -> RawWord {
        self.raw
    }

    /// Return the owning VM domain identifier.
    #[inline(always)]
    pub const fn domain_id(&self) -> u64 {
        self.domain_id
    }

    /// Check whether this local process is currently alive in `env`.
    #[inline]
    pub fn is_alive(&self, env: Env<'_>) -> bool {
        env.is_process_alive(self.clone())
    }
}

/// Call-scoped BEAM reference handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CoreReference<'a>(pub(crate) Term<'a>);
pub use self::CoreReference as Reference;

impl<'a> Reference<'a> {
    /// Rebrand this reference into `env`.
    ///
    /// # Panics
    ///
    /// Panics when `env` belongs to a different call frame.
    #[inline]
    pub fn in_env<'b>(&self, env: Env<'b>) -> Reference<'b> {
        Reference(self.0.in_env(env))
    }

    /// Convert to [`Term`].
    #[inline(always)]
    pub const fn as_term(self) -> Term<'a> {
        self.0
    }
}

impl<'a> Deref for Reference<'a> {
    type Target = Term<'a>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> From<Reference<'a>> for Term<'a> {
    #[inline(always)]
    fn from(r: Reference<'a>) -> Self {
        r.0
    }
}

impl<'a> TryFrom<Term<'a>> for Reference<'a> {
    type Error = Error;

    #[inline]
    fn try_from(term: Term<'a>) -> NifResult<Self> {
        if term.is_ref() {
            Ok(Reference(term))
        } else {
            Err(Error::BadArg)
        }
    }
}

/// Opaque resource process-monitor handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CoreMonitor {
    pub(crate) id: u64,
    pub(crate) handle: ColdHandleId,
}
pub use self::CoreMonitor as Monitor;

/// Rustler resource trait backed by `ColdResourceTable` (`HDR_COLD_HANDLE`).
pub trait CoreResource: Sized + Send + Sync + 'static {
    /// Set to `true` when [`Self::destructor`] is implemented.
    const IMPLEMENTS_DESTRUCTOR: bool = false;
    /// Set to `true` when [`Self::down`] is implemented.
    const IMPLEMENTS_DOWN: bool = false;
    /// Canonical resource type label recorded for `dreamvm dev` reload diagnostics (`ADR 0066`).
    const TYPE_NAME: &'static str = "";
    /// Deterministic 64-bit compile-time layout hash (`ADR 0066`).
    const LAYOUT_HASH: u64 = 0;

    /// Run immediately before `self` is dropped when all BEAM and Rust handles have released it.
    #[allow(unused_variables)]
    fn destructor(self, env: Env<'_>) {}

    /// Run when a process monitored via [`ResourceArc::monitor`] exits.
    #[allow(unused_variables)]
    fn down<'a>(&'a self, env: Env<'a>, pid: LocalPid, monitor: Monitor) {}

    /// Reborrows `&Self` from a type-erased `Arc` payload after layout verification (`ADR 0066`).
    #[doc(hidden)]
    #[inline]
    fn dev_reborrow_verified<'a>(
        any: &'a (dyn Any + Send + Sync),
        _stored: &dreamvm_core_heap::cold_resources::ResourceLayoutMeta,
    ) -> Option<&'a Self> {
        any.downcast_ref::<Self>()
    }
}
pub use self::CoreResource as Resource;

/// Shared Rustler resource handle backed by `ColdResourceTable` `KeepGuard`s.
pub struct CoreResourceArc<T: Resource> {
    pub(crate) cold: ColdResourceArc<runtime::CoreErasedResource>,
    pub(crate) _marker: core::marker::PhantomData<Arc<runtime::CoreResHolder<T>>>,
}
pub use self::CoreResourceArc as ResourceArc;

impl<T: Resource> RefUnwindSafe for ResourceArc<T> {}

impl<T: Resource + fmt::Debug> fmt::Debug for ResourceArc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceArc")
            .field("value", &**self)
            .field("handle", &self.cold.handle())
            .finish()
    }
}

impl<T: Resource> Clone for ResourceArc<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            cold: self.cold.clone(),
            _marker: core::marker::PhantomData,
        }
    }
}

impl<T: Resource> Deref for ResourceArc<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        T::dev_reborrow_verified(&*self.cold.payload, &self.cold.layout)
            .expect("ResourceArc dereferenced while alive")
    }
}

impl<T: Resource> From<T> for ResourceArc<T> {
    #[inline]
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: Resource> ResourceArc<T> {
    /// Allocate `data` inside the active [`runtime::CoreResourceDomain`].
    ///
    /// # Panics
    ///
    /// Panics if called during an `init!` `load` callback (recording an
    /// allocation-veto violation even if caught!), if no `CoreResourceDomain`
    /// scope is active, or if `T` has not been committed in that domain.
    pub fn new(data: T) -> Self {
        if crate::init_resource_allocation::mark_attempt() {
            panic!("rustler::ResourceArc::new is not allowed during a NIF load callback");
        }
        let domain = runtime::current_core_resource_domain().unwrap_or_else(|| {
            panic!("rustler::core_rustler::ResourceArc::new requires an active CoreResourceDomain")
        });
        domain.alloc_resource_arc(data)
    }

    /// Allocate `data` explicitly in `domain` (outside `init!` load callbacks).
    ///
    /// # Panics
    ///
    /// Panics if called during an `init!` `load` callback or if `T` is not
    /// registered in `domain`.
    pub fn new_in_domain(domain: &Arc<runtime::CoreResourceDomain>, data: T) -> Self {
        if crate::init_resource_allocation::mark_attempt() {
            panic!("rustler::ResourceArc::new is not allowed during a NIF load callback");
        }
        domain.alloc_resource_arc(data)
    }

    /// Return the underlying `ColdHandleId` in `SharedColdResourceTable`.
    #[inline]
    pub fn handle(&self) -> Option<ColdHandleId> {
        self.cold.handle()
    }

    /// Build a binary in `env` over bytes borrowed from this resource (`selector(&self)`).
    ///
    /// The binary keeps the resource alive while any term refers to it, and
    /// decodes back to this resource, as a BEAM resource binary does.
    ///
    /// # Panics
    ///
    /// Panics if `env` belongs to another VM domain.
    ///
    /// When the resource is not yet in the VM's table and the selected bytes
    /// exceed the NIF binary ceiling, the call fails as `system_limit` and the
    /// returned binary is empty.
    pub fn make_binary<'env, F>(&self, env: Env<'env>, selector: F) -> Binary<'env>
    where
        F: for<'a> FnOnce(&'a T) -> &'a [u8],
    {
        let env_domain = env.0.ctx.domain_id;
        assert_eq!(
            self.cold.domain_id, env_domain,
            "ResourceArc::make_binary cannot expose a resource from another VM"
        );
        let slice = selector(self);
        let raw = match self.cold.cold_ref() {
            Some(resource) => env
                .0
                .bridge
                .alloc_resource_bytes_raw(slice, resource.clone()),
            // A resource not yet in the VM's table has no custody to share. A copy the
            // binary ceiling refuses fails the call as `system_limit`, whatever the NIF
            // returns, and the empty binary stands in for the one it could not make.
            None => match env.0.bridge.alloc_bytes_raw(slice) {
                Ok(raw) => raw,
                Err(err) => {
                    env.note_refusal(&err);
                    env.0
                        .bridge
                        .alloc_bytes_raw(&[])
                        .expect("an empty binary is within every ceiling")
                }
            },
        };
        Binary::from_term(Term { env, raw })
            .expect("ResourceArc::make_binary allocated valid binary")
    }

    /// Monitor `pid` on behalf of this resource, firing [`Resource::down`] if `pid` exits.
    ///
    /// Returns `None` without checking the calling context when `T` has no
    /// [`Resource::down`] callback.
    ///
    /// # Panics
    ///
    /// Panics if `T` implements `down` and `caller_env` is `None` on a process NIF
    /// scheduler thread outside a resource callback, or `Some(_)` off scheduler threads.
    pub fn monitor(&self, caller_env: Option<Env<'_>>, pid: &LocalPid) -> Option<Monitor> {
        if let Some(env) = caller_env {
            return self.monitor_in_env(env, pid);
        }
        if !T::IMPLEMENTS_DOWN {
            return None;
        }
        if crate::thread::is_scheduler_thread() {
            assert!(
                runtime::in_core_resource_callback(),
                "ResourceArc::monitor requires Some(env) in a process NIF call"
            );
        }
        let domain = self.cold.domain.upgrade()?;
        domain.monitor_process::<T>(&self.cold, pid)
    }

    /// Remove an active process monitor created by this resource.
    ///
    /// Returns `false` without checking the calling context when `T` has no
    /// [`Resource::down`] callback.
    ///
    /// # Panics
    ///
    /// Panics if `T` implements `down` and `caller_env` is `None` on a process NIF
    /// scheduler thread outside a resource callback, or `Some(_)` off scheduler threads.
    pub fn demonitor(&self, caller_env: Option<Env<'_>>, monitor: &Monitor) -> bool {
        if let Some(env) = caller_env {
            return self.demonitor_in_env(env, monitor);
        }
        if !T::IMPLEMENTS_DOWN {
            return false;
        }
        if crate::thread::is_scheduler_thread() {
            assert!(
                runtime::in_core_resource_callback(),
                "ResourceArc::demonitor requires Some(env) in a process NIF call"
            );
        }
        let Some(domain) = self.cold.domain.upgrade() else {
            return false;
        };
        domain.demonitor_process(&self.cold, monitor)
    }

    fn monitor_in_env(&self, env: Env<'_>, pid: &LocalPid) -> Option<Monitor> {
        if !T::IMPLEMENTS_DOWN {
            return None;
        }
        let env_domain_id = env.0.ctx.domain_id;
        if self.cold.domain_id != env_domain_id || pid.domain_id != env_domain_id {
            return None;
        }
        if !env.is_process_alive(pid.clone()) {
            return None;
        }
        let domain = self.cold.domain.upgrade()?;
        domain.monitor_process_checked::<T>(&self.cold, pid)
    }

    fn demonitor_in_env(&self, env: Env<'_>, monitor: &Monitor) -> bool {
        if !T::IMPLEMENTS_DOWN {
            return false;
        }
        let env_domain_id = env.0.ctx.domain_id;
        if self.cold.domain_id != env_domain_id {
            return false;
        }
        let Some(domain) = self.cold.domain.upgrade() else {
            return false;
        };
        domain.demonitor_process(&self.cold, monitor)
    }
}

// ============================================================================
// `Encoder` & `Decoder<'a>` Traits and Built-in Implementations
// ============================================================================

/// Zero-staging Rustler value encoder writing directly to `Env<'a>`.
pub trait CoreEncoder {
    /// Encode `self` into `env`.
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a>;
}
pub use self::CoreEncoder as Encoder;

/// Zero-staging Rustler value decoder reading directly from `Term<'a>`.
pub trait CoreDecoder<'a>: Sized + 'a {
    /// Decode `term` into `Self`.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when `term` does not match `Self`.
    fn decode(term: Term<'a>) -> NifResult<Self>;
}
pub use self::CoreDecoder as Decoder;

impl Encoder for Term<'_> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.in_env(env)
    }
}

impl<'a> Decoder<'a> for Term<'a> {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Ok(term)
    }
}

impl<T: Encoder + ?Sized> Encoder for &T {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        (*self).encode(env)
    }
}

impl<T: Encoder> Encoder for Box<T> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_ref().encode(env)
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Box<T> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        T::decode(term).map(Box::new)
    }
}

impl Encoder for () {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        Term {
            env,
            raw: RawWord::EMPTY_TUPLE,
        }
    }
}

impl<'a> Decoder<'a> for () {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if term.raw.0 == EMPTY_TUPLE_RAW {
            Ok(())
        } else {
            Err(Error::BadArg)
        }
    }
}

impl Encoder for bool {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        Term {
            env,
            raw: RawWord::atom(if *self { ATOM_TRUE } else { ATOM_FALSE }),
        }
    }
}

impl<'a> Decoder<'a> for bool {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        match term.raw.as_atom() {
            Some(ATOM_TRUE) => Ok(true),
            Some(ATOM_FALSE) => Ok(false),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for Atom {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match env.0.bridge.intern_atom(self.as_str()) {
            Ok(id) => Term {
                env,
                raw: RawWord::atom(id),
            },
            Err(err) => env.make_refused_term(&err),
        }
    }
}

impl<'a> Decoder<'a> for Atom {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Self::from_term(term)
    }
}

// Rustler reads a narrow integer through the wider `enif_get_int` /
// `enif_get_uint` and casts it with `as`, so an in-range wide value wraps
// (`256` decodes as `0u8`) and only a value outside the wide type is `badarg`.
macro_rules! impl_fast_small_signed {
    ($($ty:ty => $wide:ty),+ $(,)?) => {
        $(
            impl Encoder for $ty {
                #[inline(always)]
                fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                    Term {
                        env,
                        raw: RawWord::small(i64::from(*self)),
                    }
                }
            }

            impl<'a> Decoder<'a> for $ty {
                #[inline(always)]
                #[allow(clippy::cast_possible_truncation, trivial_numeric_casts)]
                fn decode(term: Term<'a>) -> NifResult<Self> {
                    let v = match term.raw.as_small() {
                        Some(s) => s,
                        None => term.env.0.bridge.decode_i64_slow(term.raw)?,
                    };
                    let wide = <$wide>::try_from(v).map_err(|_| Error::BadArg)?;
                    Ok(wide as $ty)
                }
            }
        )+
    };
}

impl_fast_small_signed!(i8 => i32, i16 => i32, i32 => i32);

macro_rules! impl_fast_small_unsigned {
    ($($ty:ty => $wide:ty),+ $(,)?) => {
        $(
            impl Encoder for $ty {
                #[inline(always)]
                fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                    Term {
                        env,
                        raw: RawWord::small(i64::from(*self)),
                    }
                }
            }

            impl<'a> Decoder<'a> for $ty {
                #[inline(always)]
                #[allow(clippy::cast_possible_truncation, trivial_numeric_casts)]
                fn decode(term: Term<'a>) -> NifResult<Self> {
                    let wide = match term.raw.as_small() {
                        Some(s) => <$wide>::try_from(s).map_err(|_| Error::BadArg)?,
                        None => {
                            let v = term.env.0.bridge.decode_u64_slow(term.raw)?;
                            <$wide>::try_from(v).map_err(|_| Error::BadArg)?
                        }
                    };
                    Ok(wide as $ty)
                }
            }
        )+
    };
}

impl_fast_small_unsigned!(u8 => u32, u16 => u32, u32 => u32);

impl Encoder for i64 {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let v = *self;
        if (SMALL_MIN..=SMALL_MAX).contains(&v) {
            return Term {
                env,
                raw: RawWord::small(v),
            };
        }
        Term {
            env,
            raw: env.0.bridge.encode_i64_slow(v),
        }
    }
}

impl<'a> Decoder<'a> for i64 {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return Ok(s);
        }
        term.env.0.bridge.decode_i64_slow(term.raw)
    }
}

impl Encoder for isize {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        (*self as i64).encode(env)
    }
}

impl<'a> Decoder<'a> for isize {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        i64::decode(term).and_then(|v| isize::try_from(v).map_err(|_| Error::BadArg))
    }
}

impl Encoder for u64 {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let v = *self;
        if v <= SMALL_MAX as u64 {
            return Term {
                env,
                raw: RawWord::small(v as i64),
            };
        }
        Term {
            env,
            raw: env.0.bridge.encode_u64_slow(v),
        }
    }
}

impl<'a> Decoder<'a> for u64 {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return u64::try_from(s).map_err(|_| Error::BadArg);
        }
        term.env.0.bridge.decode_u64_slow(term.raw)
    }
}

impl Encoder for usize {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        (*self as u64).encode(env)
    }
}

impl<'a> Decoder<'a> for usize {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        u64::decode(term).and_then(|v| usize::try_from(v).map_err(|_| Error::BadArg))
    }
}

impl Encoder for i128 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let v = *self;
        if let Ok(v64) = i64::try_from(v)
            && (SMALL_MIN..=SMALL_MAX).contains(&v64)
        {
            return Term {
                env,
                raw: RawWord::small(v64),
            };
        }
        Term {
            env,
            raw: env.0.bridge.encode_i128(v),
        }
    }
}

impl<'a> Decoder<'a> for i128 {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return Ok(i128::from(s));
        }
        term.env.0.bridge.decode_i128(term.raw)
    }
}

impl Encoder for u128 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let v = *self;
        if v <= SMALL_MAX as u128 {
            return Term {
                env,
                raw: RawWord::small(v as i64),
            };
        }
        Term {
            env,
            raw: env.0.bridge.encode_u128(v),
        }
    }
}

impl<'a> Decoder<'a> for u128 {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return u128::try_from(s).map_err(|_| Error::BadArg);
        }
        term.env.0.bridge.decode_u128(term.raw)
    }
}

impl Encoder for f64 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        Term {
            env,
            raw: env.0.bridge.encode_f64(*self),
        }
    }
}

impl<'a> Decoder<'a> for f64 {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return Ok(s as f64);
        }
        term.env.0.bridge.decode_f64(term.raw)
    }
}

impl Encoder for f32 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        f64::from(*self).encode(env)
    }
}

impl<'a> Decoder<'a> for f32 {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let v = f64::decode(term)? as f32;
        if v.is_finite() {
            Ok(v)
        } else {
            Err(Error::BadArg)
        }
    }
}

impl Encoder for str {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        env.make_bytes_term(self.as_bytes())
    }
}

impl Encoder for String {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_str().encode(env)
    }
}

impl<'a> Decoder<'a> for &'a str {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let b = Binary::from_term(term)?;
        core::str::from_utf8(b.as_slice()).map_err(|_| Error::BadArg)
    }
}

impl<'a> Decoder<'a> for String {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        <&str>::decode(term).map(ToOwned::to_owned)
    }
}

impl<'a> Decoder<'a> for &'a [u8] {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Binary::from_term(term).map(|b| b.as_slice())
    }
}

impl Encoder for Binary<'_> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.to_term(env)
    }
}

impl<'a> Decoder<'a> for Binary<'a> {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Binary::from_term(term)
    }
}

impl Encoder for Bitstring<'_> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.to_term(env)
    }
}

impl<'a> Decoder<'a> for Bitstring<'a> {
    #[inline(always)]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Bitstring::from_term(term)
    }
}

impl Encoder for LocalPid {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let env_domain = env.0.ctx.domain_id;
        assert_eq!(
            self.domain_id, env_domain,
            "LocalPid cannot be encoded into another VM's Env"
        );
        Term { env, raw: self.raw }
    }
}

impl<'a> Decoder<'a> for LocalPid {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if term.raw.as_pid().is_some() {
            let domain_id = term.env.0.ctx.domain_id;
            Ok(Self {
                raw: term.raw,
                domain_id,
            })
        } else {
            Err(Error::BadArg)
        }
    }
}

impl Encoder for Reference<'_> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.0.in_env(env)
    }
}

impl<'a> Decoder<'a> for Reference<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if term.is_ref() {
            Ok(Reference(term))
        } else {
            Err(Error::BadArg)
        }
    }
}

impl<'a> Decoder<'a> for ListIterator<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Self::new(term).ok_or(Error::BadArg)
    }
}

impl<'a> Decoder<'a> for MapIterator<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Self::new(term).ok_or(Error::BadArg)
    }
}

impl<T: Encoder> Encoder for [T] {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        const INLINE: usize = 16;
        if self.is_empty() {
            return Term::list_new_empty(env);
        }
        if self.len() <= INLINE {
            let mut raws = [RawWord::NIL; INLINE];
            for (dst, item) in raws.iter_mut().zip(self.iter()) {
                *dst = item.encode(env).raw;
            }
            return Term {
                env,
                raw: env.0.bridge.encode_list_raw(&raws[..self.len()]),
            };
        }
        let mut raws = Vec::with_capacity(self.len());
        for item in self {
            raws.push(item.encode(env).raw);
        }
        Term {
            env,
            raw: env.0.bridge.encode_list_raw(&raws),
        }
    }
}

impl<T: Encoder> Encoder for Vec<T> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_slice().encode(env)
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Vec<T> {
    /// As Rustler's, it collects a [`ListIterator`], whose `next` panics at an
    /// improper tail, so the caller sees `nif_panicked` rather than `badarg`.
    fn decode(term: Term<'a>) -> NifResult<Self> {
        term.into_list_iterator()?.map(T::decode).collect()
    }
}

impl<T: Encoder> Encoder for Option<T> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match self {
            Some(v) => v.encode(env),
            None => match env.0.bridge.intern_atom("nil") {
                Ok(id) => Term {
                    env,
                    raw: RawWord::atom(id),
                },
                // `nil` is a distinct value from `undefined`, `ErlOption`'s absence
                // marker, so a refused `nil` fails the call rather than decoding as
                // a different value.
                Err(err) => env.make_refused_term(&err),
            },
        }
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Option<T> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Ok(v) = T::decode(term) {
            return Ok(Some(v));
        }
        if let Some(id) = term.raw.as_atom()
            && term.env.0.atoms.with_read_slice(|slice| {
                slice.get(id as usize).is_some_and(|s| s.as_str() == "nil")
            })
        {
            return Ok(None);
        }
        Err(Error::BadArg)
    }
}

impl<T: Encoder> Encoder for ErlOption<T> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match &self.0 {
            Some(v) => v.encode(env),
            None => Term {
                env,
                raw: RawWord::atom(ATOM_UNDEFINED),
            },
        }
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for ErlOption<T> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Ok(v) = T::decode(term) {
            return Ok(ErlOption(Some(v)));
        }
        if term.raw.as_atom() == Some(ATOM_UNDEFINED) {
            return Ok(ErlOption(None));
        }
        Err(Error::BadArg)
    }
}

impl<T: Encoder, E: Encoder> Encoder for Result<T, E> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match self {
            Ok(v) => env.ok_tuple(v),
            Err(e) => env.error_tuple(e),
        }
    }
}

impl<'a, T: Decoder<'a>, E: Decoder<'a>> Decoder<'a> for Result<T, E> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if term.env.0.bridge.tuple_arity(term.raw)? != 2 {
            return Err(Error::BadArg);
        }
        let tag = term.env.0.bridge.tuple_element_raw(term.raw, 0)?;
        let payload = Term {
            env: term.env,
            raw: term.env.0.bridge.tuple_element_raw(term.raw, 1)?,
        };
        match tag.as_atom() {
            Some(ATOM_OK) => Ok(Ok(T::decode(payload)?)),
            Some(ATOM_ERROR) => Ok(Err(E::decode(payload)?)),
            _ => Err(Error::BadArg),
        }
    }
}

impl<K, V, S> Encoder for HashMap<K, V, S>
where
    K: Encoder + Eq + Hash,
    V: Encoder,
    S: core::hash::BuildHasher,
{
    /// Two Rust keys that encode to one term are a duplicate key. As in Rustler,
    /// which unwraps the exact map constructor's error, that panics, so the call
    /// raises `error:nif_panicked` rather than letting the later entry overwrite
    /// the earlier. A map the VM refuses to admit (over its container limit) fails
    /// the call as `system_limit` instead.
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let (keys, values): (Vec<_>, Vec<_>) = self.iter().unzip();
        match Term::map_from_arrays(env, &keys, &values) {
            Ok(term) => term,
            Err(err @ Error::RaiseAtom("system_limit")) => env.make_refused_term(&err),
            // Two refused keys both encode to `NON_VALUE` and look like a
            // duplicate; the recorded refusal is the real cause.
            Err(_) if env.0.system_limit_refused.get() => Term {
                env,
                raw: RawWord::NON_VALUE,
            },
            Err(err) => panic!("called `Result::unwrap()` on an `Err` value: {err:?}"),
        }
    }
}

impl<'a, K, V, S> Decoder<'a> for HashMap<K, V, S>
where
    K: Decoder<'a> + Eq + Hash,
    V: Decoder<'a>,
    S: core::hash::BuildHasher + Default + 'a,
{
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let size = term.map_size()?;
        let iter = MapIterator::new(term).ok_or(Error::BadArg)?;
        let mut out = HashMap::with_capacity_and_hasher(size, S::default());
        for (k, v) in iter {
            out.insert(K::decode(k)?, V::decode(v)?);
        }
        Ok(out)
    }
}

macro_rules! impl_core_tuple {
    ($len:literal; $($ty:ident $idx:tt),+) => {
        impl<$($ty: Encoder),+> Encoder for ($($ty,)+) {
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                let words = [$(self.$idx.encode(env).raw),+];
                Term {
                    env,
                    raw: env.0.bridge.make_tuple_raw(&words),
                }
            }
        }

        impl<'a, $($ty: Decoder<'a>),+> Decoder<'a> for ($($ty,)+) {
            fn decode(term: Term<'a>) -> NifResult<Self> {
                if term.env.0.bridge.tuple_arity(term.raw)? != $len {
                    return Err(Error::BadArg);
                }
                Ok(($($ty::decode(Term {
                    env: term.env,
                    raw: term.env.0.bridge.tuple_element_raw(term.raw, $idx)?,
                })?,)+))
            }
        }
    };
}

impl_core_tuple!(1; A 0);
impl_core_tuple!(2; A 0, B 1);
impl_core_tuple!(3; A 0, B 1, C 2);
impl_core_tuple!(4; A 0, B 1, C 2, D 3);
impl_core_tuple!(5; A 0, B 1, C 2, D 3, E 4);
impl_core_tuple!(6; A 0, B 1, C 2, D 3, E 4, F 5);
impl_core_tuple!(7; A 0, B 1, C 2, D 3, E 4, F 5, G 6);

impl<'a, T: Decoder<'a>> Decoder<'a> for core::ops::RangeInclusive<T> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let name: Atom = term.map_get(types::atom::__struct__())?.decode()?;
        if name.as_str() != "Elixir.Range" {
            return Err(Error::BadArg);
        }
        let first = term.map_get(types::atom::first())?.decode()?;
        let last = term.map_get(types::atom::last())?.decode()?;
        if let Ok(step) = term.map_get(types::atom::step())
            && step.decode::<i64>()? != 1
        {
            return Err(Error::BadArg);
        }
        Ok(first..=last)
    }
}

impl Encoder for std::path::Path {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_os_str().to_str().encode(env)
    }
}

impl Encoder for std::path::PathBuf {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_path().encode(env)
    }
}

impl<'a> Decoder<'a> for &'a std::path::Path {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let binary = term.decode_as_binary().map_err(|_| Error::BadArg)?;
        let string = core::str::from_utf8(binary.as_slice()).map_err(|_| Error::BadArg)?;
        Ok(std::path::Path::new(string))
    }
}

impl<'a> Decoder<'a> for std::path::PathBuf {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        term.decode::<&str>().map(std::path::PathBuf::from)
    }
}

/// ETF tags for integers outside `i128`/`u128`: `SMALL_BIG_EXT` and `LARGE_BIG_EXT`.
#[cfg(feature = "big_integer")]
const ETF_SMALL_BIG: u8 = 110;
#[cfg(feature = "big_integer")]
const ETF_LARGE_BIG: u8 = 111;

#[cfg(feature = "big_integer")]
impl Encoder for num_bigint::BigInt {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        if let Ok(v) = i128::try_from(self) {
            return v.encode(env);
        }
        if let Ok(u) = u128::try_from(self) {
            return u.encode(env);
        }
        // Wider values travel as ETF big-integer bytes: little-endian
        // magnitude digits after a sign byte, as `term_to_binary/1` writes them.
        let (sign, digits) = self.to_bytes_le();
        let mut etf = Vec::with_capacity(digits.len() + 7);
        etf.push(131);
        match u8::try_from(digits.len()) {
            Ok(len) => etf.extend_from_slice(&[ETF_SMALL_BIG, len]),
            Err(_) => {
                let Ok(len) = u32::try_from(digits.len()) else {
                    return env.make_badarg_term();
                };
                etf.push(ETF_LARGE_BIG);
                etf.extend_from_slice(&len.to_be_bytes());
            }
        }
        etf.push(u8::from(sign == num_bigint::Sign::Minus));
        etf.extend_from_slice(&digits);
        match env.binary_to_term(&etf) {
            Some((term, _)) => term,
            None => env.make_badarg_term(),
        }
    }
}

#[cfg(feature = "big_integer")]
impl<'a> Decoder<'a> for num_bigint::BigInt {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return Ok(num_bigint::BigInt::from(s));
        }
        if let Ok(v) = i128::decode(term) {
            return Ok(num_bigint::BigInt::from(v));
        }
        if let Ok(u) = u128::decode(term) {
            return Ok(num_bigint::BigInt::from(u));
        }
        let (is_negative, digits) = term.env.0.bridge.decode_bigint_le(term.raw)?;
        let sign = if is_negative {
            num_bigint::Sign::Minus
        } else {
            num_bigint::Sign::Plus
        };
        Ok(num_bigint::BigInt::from_bytes_le(sign, &digits))
    }
}

impl Encoder for Truthy {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.0.encode(env)
    }
}

impl<'a> Decoder<'a> for Truthy {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let is_falsey = match term.raw.as_atom() {
            Some(ATOM_FALSE) => true,
            Some(id) => term.env.0.atoms.with_read_slice(|slice| {
                slice.get(id as usize).is_some_and(|s| s.as_str() == "nil")
            }),
            None => false,
        };
        Ok(Self(!is_falsey))
    }
}

impl<T: Resource> Encoder for ResourceArc<T> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let env_domain = env.0.ctx.domain_id;
        assert_eq!(
            self.cold.domain_id, env_domain,
            "ResourceArc cannot be encoded into another VM's Env"
        );
        let raw = env.0.bridge.encode_cold_resource(&self.cold);
        Term { env, raw }
    }
}

struct StaleDevResourceErrorTuple {
    type_name: &'static str,
    old_gen: u32,
    new_gen: u32,
}

impl Encoder for StaleDevResourceErrorTuple {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let tag = Term {
            env,
            raw: RawWord::atom(env.0.atoms.intern("stale_dev_resource")),
        };
        let name = Term {
            env,
            raw: RawWord::atom(env.0.atoms.intern(self.type_name)),
        };
        (tag, name, self.old_gen, self.new_gen).encode(env)
    }
}

impl<'a, T: Resource + 'a> Decoder<'a> for ResourceArc<T> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let cold = term.env.0.bridge.decode_cold_resource(term.raw)?;
        let ctx = &term.env.0.ctx;
        if cold.domain_id != ctx.domain_id {
            return Err(Error::BadArg);
        }
        if let Some(domain) = ctx.domain
            && let Some((type_name, old_gen, new_gen)) = domain.check_stale_dev_resource::<T>(&cold)
        {
            return Err(Error::RaiseTerm(Box::new(StaleDevResourceErrorTuple {
                type_name,
                old_gen,
                new_gen,
            })));
        }
        if !ctx
            .domain
            .is_some_and(|d| d.is_current_type_instance(&cold))
        {
            return Err(Error::BadArg);
        }
        if cold.handle().map(|h| h.kind) != Some(ColdKind::Resource) {
            return Err(Error::BadArg);
        }
        if T::dev_reborrow_verified(&*cold.payload, &cold.layout).is_none() {
            return Err(Error::BadArg);
        }
        Ok(Self {
            cold,
            _marker: core::marker::PhantomData,
        })
    }
}

impl<'a, T: Resource + 'a> Decoder<'a> for &'a T {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Ok(cold) = term.env.0.bridge.decode_cold_resource(term.raw)
            && cold.domain_id == term.env.0.ctx.domain_id
            && let Some(domain) = term.env.0.ctx.domain
            && let Some((type_name, old_gen, new_gen)) = domain.check_stale_dev_resource::<T>(&cold)
        {
            return Err(Error::RaiseTerm(Box::new(StaleDevResourceErrorTuple {
                type_name,
                old_gen,
                new_gen,
            })));
        }
        term.try_get_resource::<T>().ok_or(Error::BadArg)
    }
}

// ============================================================================
// Rustler `0.37.4` Submodule Paths (`schedule`, `thread`, `error`, `return`, `types`)
// ============================================================================

pub use schedule::SchedulerFlags;

/// Scheduling class and cooperative timeslice helpers.
pub mod schedule {
    use super::Env;

    /// Scheduler class selected for a Rustler NIF.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum CoreSchedulerFlags {
        /// Normal BEAM scheduler thread.
        Normal = 0,
        /// Dirty CPU worker thread.
        DirtyCpu = 1,
        /// Dirty I/O worker thread.
        DirtyIo = 2,
    }
    pub use self::CoreSchedulerFlags as SchedulerFlags;

    /// Charge `percent` (`1..=100`, `40` reductions per percent) to the caller's budget.
    #[inline]
    pub fn consume_timeslice(env: Env<'_>, percent: i32) -> bool {
        env.consume_timeslice(percent)
    }
}

/// Scheduler-context query matching `rustler::thread`.
pub mod thread {
    /// Return `true` while executing an admitted normal/dirty NIF, load, or resource callback.
    #[inline]
    pub fn is_scheduler_thread() -> bool {
        crate::thread::is_scheduler_thread()
    }
}

/// Error module alias matching `rustler::error`.
pub mod error {
    pub use super::Error;
}

/// Return module alias matching `rustler::return`.
pub mod r#return {
    pub use super::Return;
}

/// Type helpers matching `rustler::types` (used by `Nif*` / `CoreNif*` derives and user NIFs).
pub mod types {
    pub use super::{
        Atom, Binary, Bitstring, CoreLocalPid, CoreNewBinary, CoreOwnedBinary, Decoder, Encoder,
        ErlOption, ListIterator, LocalPid, MapIterator, NewBinary, OwnedBinary, Reference, Truthy,
    };
    #[cfg(feature = "big_integer")]
    pub use num_bigint::BigInt;

    /// Arbitrary-precision integer module (`feature = "big_integer"`).
    #[cfg(feature = "big_integer")]
    pub mod big_int {
        pub use num_bigint::BigInt;
    }

    /// Atom helpers and standard constants.
    pub mod atom {
        pub use super::super::Atom;
        use super::super::{Term, Truthy};

        super::super::atoms! {
            /// Standard `:ok` atom.
            ok,
            /// Standard `:error` atom.
            error,
            /// Standard `:true` atom.
            true_ = "true",
            /// Standard `:false` atom.
            false_ = "false",
            /// Standard `:undefined` atom.
            undefined,
            /// Elixir `:nil` atom.
            nil,
            /// Standard `:badarg` atom.
            badarg,
            /// Elixir struct marker `:__struct__`.
            __struct__,
            /// Elixir Range `:first` key.
            first,
            /// Elixir Range `:last` key.
            last,
            /// Elixir Range `:step` key.
            step,
            /// Standard `:nif_panicked` atom.
            nif_panicked,
        }

        /// Return Elixir truthiness of `term` (`false` only for `:false` and `:nil`).
        #[inline]
        pub fn is_truthy(term: Term<'_>) -> bool {
            term.decode::<Truthy>().map(|t| t.0).unwrap_or(true)
        }
    }

    /// Binary types module.
    pub mod binary {
        pub use super::super::{
            Binary, Bitstring, CoreNewBinary, CoreOwnedBinary, NewBinary, OwnedBinary,
        };
    }

    /// Elixir struct helpers.
    pub mod elixir_struct {
        use super::super::{Atom, Env, NifResult, Term};

        /// Return the module atom stored under an Elixir struct's `__struct__` key.
        ///
        /// # Errors
        ///
        /// Returns `Error::BadArg` when `map` is not an Elixir struct map.
        #[inline]
        pub fn get_ex_struct_name(map: Term<'_>) -> NifResult<Atom> {
            map.map_get(super::atom::__struct__())
                .and_then(Atom::from_term)
        }

        /// Construct an empty Elixir struct map for `struct_module`.
        ///
        /// # Errors
        ///
        /// Returns `Error::BadArg` when `struct_module` is not valid Latin-1 or exceeds 255 bytes.
        #[inline]
        pub fn make_ex_struct<'a>(env: Env<'a>, struct_module: &str) -> NifResult<Term<'a>> {
            let module = Atom::from_str(env, struct_module)?;
            Term::map_new(env).map_put(super::atom::__struct__(), module)
        }
    }

    /// Erlang option compatibility path.
    pub mod erlang_option {
        pub use super::super::ErlOption;
    }

    /// 128-bit integer codec marker module.
    pub mod i128 {}

    /// List iterator module.
    pub mod list {
        pub use super::super::ListIterator;
    }

    /// LocalPid compatibility path.
    pub mod local_pid {
        pub use super::super::LocalPid;
    }

    /// Map iterator and constructor helpers.
    pub mod map {
        pub use super::super::MapIterator;
        use super::super::{Env, NifResult, Term};

        /// Construct `{}` empty map in `env`.
        #[inline]
        pub fn map_new(env: Env<'_>) -> Term<'_> {
            Term::map_new(env)
        }

        /// Construct a map from parallel [`Term`] arrays.
        ///
        /// # Errors
        ///
        /// Returns `BadArg` if lengths differ or duplicate keys exist.
        #[inline]
        pub fn map_from_arrays<'a>(
            env: Env<'a>,
            keys: &[Term<'a>],
            vals: &[Term<'a>],
        ) -> NifResult<Term<'a>> {
            Term::map_from_term_arrays(env, keys, vals)
        }
    }

    /// Path codec marker module.
    pub mod path {}

    /// LocalPid alias module.
    pub mod pid {
        pub use super::super::{CoreLocalPid, LocalPid};
    }

    /// Primitive scalar codec marker module.
    pub mod primitive {}

    /// Reference compatibility path.
    pub mod reference {
        pub use super::super::Reference;
    }

    /// String codec marker module.
    pub mod string {}

    /// Tuple construction and unpacking helpers used by `NifTuple`, `NifRecord`, and `NifTaggedEnum`.
    pub mod tuple {
        use super::super::{Env, Error, NifResult, Term};

        /// Construct a tuple from `terms` in `env`.
        #[inline]
        pub fn make_tuple<'a>(env: Env<'a>, terms: &[Term<'_>]) -> Term<'a> {
            const INLINE: usize = 16;
            if terms.is_empty() {
                return Term {
                    env,
                    raw: super::super::RawWord::EMPTY_TUPLE,
                };
            }
            if terms.len() <= INLINE {
                let mut raws = [super::super::RawWord::NIL; INLINE];
                for (dst, t) in raws.iter_mut().zip(terms.iter()) {
                    *dst = t.in_env(env).raw;
                }
                return Term {
                    env,
                    raw: env.0.bridge.make_tuple_raw(&raws[..terms.len()]),
                };
            }
            let mut raws = Vec::with_capacity(terms.len());
            for t in terms {
                raws.push(t.in_env(env).raw);
            }
            Term {
                env,
                raw: env.0.bridge.make_tuple_raw(&raws),
            }
        }

        /// Unpack `term` into a `Vec<Term<'a>>` if `term` is a tuple.
        ///
        /// # Errors
        ///
        /// Returns [`Error::BadArg`] when `term` is not a tuple.
        #[inline]
        pub fn get_tuple(term: Term<'_>) -> NifResult<Vec<Term<'_>>> {
            let raws = term
                .env
                .0
                .bridge
                .get_tuple_raw(term.raw)
                .map_err(|_| Error::BadArg)?;
            Ok(raws
                .into_iter()
                .map(|raw| Term { env: term.env, raw })
                .collect())
        }
    }

    /// Elixir truthiness module.
    pub mod truthy {
        pub use super::super::Truthy;
    }
}

#[cfg(test)]
mod owned_binary_tests {
    use super::OwnedBinary;
    use dreamvm_core_bif::nif_rustler_bridge::MAX_NIF_BINARY_BYTES;

    #[test]
    fn realloc_or_copy_grows_and_shrinks() {
        let mut bin = OwnedBinary::new(4).expect("alloc 4 bytes");
        bin.as_mut_slice().copy_from_slice(b"abcd");

        bin.realloc_or_copy(8);
        assert_eq!(bin.as_slice(), b"abcd\0\0\0\0");

        bin.realloc_or_copy(2);
        assert_eq!(bin.as_slice(), b"ab");
    }

    #[test]
    fn realloc_or_copy_falls_back_to_fresh_copy_when_realloc_returns_false() {
        let mut bin = OwnedBinary::new(4).expect("alloc 4 bytes");
        bin.as_mut_slice().copy_from_slice(b"wxyz");
        let old_ptr = bin.as_slice().as_ptr();

        // Simulate in-place realloc refusal on growth.
        bin.realloc_or_copy_with(6, |_, _| false);
        assert_eq!(bin.as_slice(), b"wxyz\0\0");
        let grown_ptr = bin.as_slice().as_ptr();
        assert_ne!(
            grown_ptr, old_ptr,
            "fallback copy should replace the backing buffer"
        );

        // Simulate in-place realloc refusal on shrink.
        bin.realloc_or_copy_with(3, |_, _| false);
        assert_eq!(bin.as_slice(), b"wxy");
    }

    /// An iterator whose bounds say more than it yields.
    struct LooseHint {
        left: u8,
        bounds: (usize, Option<usize>),
    }

    impl Iterator for LooseHint {
        type Item = u8;

        fn next(&mut self) -> Option<u8> {
            self.left = self.left.checked_sub(1)?;
            Some(self.left)
        }

        fn size_hint(&self) -> (usize, Option<usize>) {
            self.bounds
        }
    }

    #[test]
    fn collecting_ignores_an_upper_bound_past_the_ceiling_it_never_reaches() {
        for upper in [MAX_NIF_BINARY_BYTES + 1, usize::MAX] {
            let bin: OwnedBinary = LooseHint {
                left: 3,
                bounds: (0, Some(upper)),
            }
            .collect();
            assert_eq!(bin.as_slice(), [2, 1, 0]);
        }
    }

    #[test]
    fn collecting_reserves_the_lower_bound_and_a_bounded_share_of_the_upper() {
        use super::{MAX_COLLECT_RESERVE, collect_initial_capacity};
        // An exact size is reserved whole, however large.
        assert_eq!(
            collect_initial_capacity(5_000_000, Some(5_000_000)),
            5_000_000
        );
        // A loose upper bound is trusted only up to the reserve cap.
        assert_eq!(collect_initial_capacity(0, Some(100)), 100);
        assert_eq!(
            collect_initial_capacity(7, Some(usize::MAX)),
            MAX_COLLECT_RESERVE
        );
        assert_eq!(collect_initial_capacity(0, None), 0);
        assert_eq!(collect_initial_capacity(9, None), 9);
    }

    #[test]
    fn collecting_grows_to_the_ceiling_not_past_it() {
        assert_eq!(super::collect_grown_capacity(0), 1);
        assert_eq!(super::collect_grown_capacity(10), 16);
        // A binary that already holds 200 MiB may still take one more byte.
        let len = 200 << 20;
        assert_eq!(super::collect_grown_capacity(len), MAX_NIF_BINARY_BYTES);
        assert_eq!(
            super::collect_grown_capacity(MAX_NIF_BINARY_BYTES - 1),
            MAX_NIF_BINARY_BYTES
        );
    }

    #[test]
    #[should_panic(expected = "OwnedBinary::realloc_or_copy allocation failed")]
    fn realloc_or_copy_panics_when_size_exceeds_nif_ceiling() {
        let mut bin = OwnedBinary::new(4).expect("alloc 4 bytes");
        bin.realloc_or_copy(MAX_NIF_BINARY_BYTES + 1);
    }
}

#[cfg(test)]
mod direct_subbinary_tests {
    use super::*;
    use crate::core_rustler::runtime::CoreResourceDomain;
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_heap::RegionOwner;

    #[test]
    fn a_refused_subbinary_range_pins_no_parent_bytes() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let mut owner = RegionOwner::with_capacity(4096, 64);
        owner
            .with_bif_ctx(|ctx| {
                let call_ctx = NifCallCtx::new(ctx, &domain.atoms, &domain.table, None, None);
                let bridge = DirectNifCallBridge::new(call_ctx);
                let parent = bridge
                    .alloc_bytes_raw(&[7_u8; 200])
                    .expect("a 200-byte binary is within the ceiling");
                let pinned = || bridge.pins.small_count.get() + bridge.pins.refc_count.get();

                assert!(bridge.make_subbinary(parent, 150, 100).is_err());
                assert!(bridge.make_subbinary(parent, usize::MAX, 2).is_err());
                assert!(bridge.make_subbinary(parent, 1, usize::MAX).is_err());
                assert_eq!(pinned(), 0, "a refused range retains no parent bytes");

                let (sub, _) = bridge
                    .make_subbinary(parent, 10, 20)
                    .expect("an in-range subbinary");
                assert_eq!(sub, &[7_u8; 20]);
                assert_eq!(pinned(), 1, "an accepted range pins its parent once");
            })
            .expect("with_bif_ctx");
    }
}

#[cfg(test)]
mod resource_binary_tests {
    use super::*;
    use crate::core_rustler::runtime::CoreResourceDomain;
    use dreamvm_core_bif::{BifErr, RegionOwnerBifExt as _};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::cold_resources::ResourceLayoutMeta;

    struct Bytes(Vec<u8>);
    impl Resource for Bytes {}

    /// A resource handle with no custody in the VM's table, as one made outside it.
    fn unshared_handle(domain: &Arc<CoreResourceDomain>, bytes: Vec<u8>) -> ResourceArc<Bytes> {
        let erased = Arc::new(runtime::CoreErasedResource {
            domain_id: domain.domain_id(),
            domain: Arc::downgrade(domain),
            type_id: core::any::TypeId::of::<Bytes>(),
            type_instance: 0,
            layout: ResourceLayoutMeta::with_shape(
                "Bytes",
                0,
                0,
                core::mem::size_of::<Bytes>(),
                core::mem::align_of::<Bytes>(),
            ),
            payload: Arc::new(Bytes(bytes)),
            holder: Arc::new(()),
        });
        ResourceArc {
            cold: ColdResourceArc::from_arc(erased, None),
            _marker: core::marker::PhantomData,
        }
    }

    fn make_binary_call(bytes: Vec<u8>) -> (Result<(), BifErr>, usize) {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let handle = unshared_handle(&domain, bytes);
        let mut owner = RegionOwner::with_capacity(4096, 64);
        let mut len = 0;
        let (outcome, _) = owner
            .with_bif_ctx(|ctx| {
                runtime::run_core_nif(ctx, &domain, None, &[], |env, _| {
                    let binary = handle.make_binary(env, |value| value.0.as_slice());
                    len = binary.len();
                    Ok(binary.to_term(env))
                })
                .into_result()
                .map(|_| ())
            })
            .expect("with_bif_ctx");
        (outcome, len)
    }

    #[test]
    fn a_copied_resource_binary_holds_the_selected_bytes() {
        assert_eq!(make_binary_call(vec![9; 40]), (Ok(()), 40));
    }

    #[test]
    fn a_copy_the_binary_ceiling_refuses_fails_the_call_as_system_limit() {
        // The handle's bytes are copied, and the copy is refused rather than panicking.
        let (outcome, len) = make_binary_call(vec![0; MAX_NIF_BINARY_BYTES + 1]);
        assert_eq!(outcome, Err(BifErr::SystemLimit));
        assert_eq!(len, 0, "an empty binary stands in for the refused copy");
    }
}

#[cfg(test)]
mod closure_etf_budget_tests {
    use super::*;
    use crate::core_rustler::runtime::CoreResourceDomain;
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_heap::RegionOwner;

    /// Module `m`'s only lambda, in a VM without an `init` process.
    struct OneLambda(u32);

    impl LocalFunEncoder for OneLambda {
        fn lambda(&self, _flags: u8, _packed: u64) -> Option<LocalFunWireMeta> {
            Some(LocalFunWireMeta {
                mod_atom: self.0,
                arity: 0,
                uniq: [7; 16],
                index: 0,
                old_index: 0,
                old_uniq: 0,
            })
        }

        fn creator(&self) -> Option<RawWord> {
            None
        }
    }

    #[test]
    fn a_closure_with_a_captured_binary_is_refused_one_byte_below_its_size() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let atoms = &domain.atoms;
        let nodes = NodeIdentityTable::new();
        let vm_id = VmIdentity::new(atoms, "nonode@nohost", 0);
        let funs = CallerLocalFuns {
            vm: &OneLambda(atoms.intern("m")),
            caller: RawWord::pid(1, 0),
        };
        let check = |bridge: &dyn ErasedBridge, closure| {
            let encode =
                |max| bridge.to_etf_bytes(closure, atoms, &nodes, &vm_id, Some(&funs), max);
            let whole = encode(MAX_NIF_BINARY_BYTES).expect("the closure encodes");
            assert!(whole.ends_with(&[9; 1000]), "the captured binary is last");
            assert_eq!(encode(whole.len()).expect("the exact size fits"), whole);
            let refused = encode(whole.len() - 1);
            assert!(
                matches!(refused, Err(Error::RaiseAtom("system_limit"))),
                "{refused:?}"
            );
            whole
        };

        let mut owner = RegionOwner::with_capacity(4096, 64);
        owner
            .with_bif_ctx(|ctx| {
                let captured =
                    dreamvm_core_bif::term_ops::alloc_binary_in_heap(&mut ctx.heap, &[9; 1000]);
                let closure = ctx.heap.alloc_closure(0, 0, &[captured]);
                let call_ctx = NifCallCtx::new(ctx, atoms, &domain.table, None, None);
                let direct = DirectNifCallBridge::new(call_ctx);
                let normal = check(&direct, closure);

                // A dirty worker holds the closure in an arena of its own.
                let slab = direct
                    .detach_to_slab(closure, atoms)
                    .expect("the closure detaches");
                let mut arena = DetachedArena::with_atoms(Arc::clone(atoms));
                let dirty = arena.run(|bridge| {
                    let closure = slab.copy_into_env(bridge).expect("the closure copies");
                    check(&BridgeHolder { bridge }, closure.raw())
                });
                assert_eq!(dirty, normal);
            })
            .expect("with_bif_ctx");
    }
}
