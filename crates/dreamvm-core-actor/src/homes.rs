//! The polyglot DREAM Rust process homes sharing the unified `128 B` `ActorHot`, `Pid`,
//! `MailboxQueue`, links, monitors, and `OriginAlloc<Processes>` arenas (`#![forbid(unsafe_code)]`):
//!
//! 1. **`AsyncFutureHome` (`HomeTag::RustAsync`)**: drives `Future<Output = RawWord> + Send`
//!    tasks with `AsyncHandle`, Drop-safe `PendingRequest` (`monitor` + one-shot `alias`
//!    retirement before mailbox reuse), and same-pid `.beam` `apply` / `apply_caught`.
//! 2. **`ServiceHome<S: TypedGenServer>` (`HomeTag::RustService`)**: OTP `$gen_call` /
//!    `$gen_cast` / `handle_info` callback loop with zero-AST `BeamEncode` / `BeamDecode`
//!    and `CallAction::Defer` late-reply handles.
//! 3. **`FiberHome` (`HomeTag::RustFiber`)**: scheduler-pinned (`pinned = true`) yielding
//!    state-machine coroutine with GC-relocated `pinned_roots_mut` and `system_limit`
//!    rejection on cross-scheduler migration.
//! 4. **`ThreadHome` (`HomeTag::RustThread`)**: dedicated off-scheduler OS thread bounded by
//!    `ThreadTierPool` (releasing permit strictly after `DrainThreadIdle`), communicating via
//!    `SPACE_DETACHED` `DetachedTerm`s while retaining its `Actor` `Pid`, mailbox, and monitors.
//!
//! An external `AsyncFutureHome` (`AsyncFutureHome::external`) backs `with_process`: its
//! body is polled by the caller's executor while the scheduler drives its commands.

use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::task::{Context, Poll, Waker};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::Wake;
use std::time::{Duration, Instant};

use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::{RegionOwner, TurnRead};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, BrandWord, HDR_FLATMAP, HDR_SUBTAG_MASK, HDR_TUPLE,
    RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::kernel::{DetachedTerm, alloc_kernel_ref_id};
use crate::{ExecutionHome, HomeTag};

// ============================================================================
// 1. Zero-AST `BeamEncode` & `BeamDecode<'a, 'turn>` + `FlatMapFieldCache`
// ============================================================================

/// Zero-AST encoder writing Rust values directly onto a process `RegionOwner` (`Young`),
/// without constructing an intermediate `Term` enum tree.
pub trait BeamEncode {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord;

    fn encode_detached(&self) -> DetachedTerm {
        let mut temp = RegionOwner::with_capacity(16, 8);
        let root = self.encode_to_owner(&mut temp);
        DetachedTerm::from_owner(&mut temp, root)
    }
}

/// Zero-AST decoder reading Rust values directly from a `'turn`-branded `TurnRead`.
pub trait BeamDecode<'a, 'turn>: Sized {
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self>;
}

#[inline]
pub fn decode_from_owner<T>(owner: &RegionOwner, raw: RawWord) -> Option<T>
where
    T: for<'a, 'turn> BeamDecode<'a, 'turn>,
{
    owner
        .with_turn_read(raw, |read, bw| T::decode_from_turn(read, bw))
        .flatten()
}

/// Passes the word through unchanged. A word that points into a heap must already
/// name live storage in the destination `owner`; the encoder copies nothing.
/// [`BeamEncode::encode_detached`] therefore needs an immediate word, since it
/// encodes into a fresh temporary owner.
impl BeamEncode for RawWord {
    #[inline(always)]
    fn encode_to_owner(&self, _owner: &mut RegionOwner) -> RawWord {
        *self
    }
}

/// Returns the raw word, dropping the turn brand; a pointer in it is only valid in
/// the heap it was read from.
impl<'a, 'turn> BeamDecode<'a, 'turn> for RawWord {
    #[inline(always)]
    fn decode_from_turn(_read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        Some(word.raw())
    }
}

impl BeamEncode for i64 {
    #[inline]
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        if let Some(w) = RawWord::try_from_i64(*self) {
            return w;
        }
        owner.reserve_young(2);
        let idx = owner.young_top;
        owner.young[idx] = RawWord::big_int_header(*self < 0, 1);
        owner.young[idx + 1] = RawWord(self.unsigned_abs());
        owner.young_top = idx + 2;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
    }
}

impl<'a, 'turn> BeamDecode<'a, 'turn> for i64 {
    #[inline]
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        if let Some(s) = word.as_small() {
            return Some(s);
        }
        let view = dreamvm_core_heap::bigint::read_bigint_view(read, word)?;
        let mut limbs = view.limbs();
        if limbs.len() != 1 {
            return None;
        }
        let mag = limbs.next()?;
        if view.is_negative {
            if mag == (i64::MIN as u64) {
                Some(i64::MIN)
            } else {
                i64::try_from(mag).ok().map(|v| -v)
            }
        } else {
            i64::try_from(mag).ok()
        }
    }
}

impl BeamEncode for i32 {
    #[inline(always)]
    fn encode_to_owner(&self, _owner: &mut RegionOwner) -> RawWord {
        RawWord::small(*self as i64)
    }
}

impl<'a, 'turn> BeamDecode<'a, 'turn> for i32 {
    #[inline(always)]
    fn decode_from_turn(_read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        i32::try_from(word.as_small()?).ok()
    }
}

impl BeamEncode for bool {
    #[inline(always)]
    fn encode_to_owner(&self, _owner: &mut RegionOwner) -> RawWord {
        RawWord::atom(if *self { ATOM_TRUE } else { ATOM_FALSE })
    }
}

impl<'a, 'turn> BeamDecode<'a, 'turn> for bool {
    #[inline(always)]
    fn decode_from_turn(_read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        match word.as_atom()? {
            ATOM_TRUE => Some(true),
            ATOM_FALSE => Some(false),
            _ => None,
        }
    }
}

/// BEAM floats are finite, so callers must pass a finite value; this encoder
/// writes the bits it is given without checking.
impl BeamEncode for f64 {
    #[inline]
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        owner.reserve_young(2);
        let idx = owner.young_top;
        owner.young[idx] = RawWord::float_header();
        owner.young[idx + 1] = RawWord(self.to_bits());
        owner.young_top = idx + 2;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
    }
}

impl<'a, 'turn> BeamDecode<'a, 'turn> for f64 {
    #[inline]
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        read.as_float(word)
    }
}

impl BeamEncode for [u8] {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        let need = if self.len() <= dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT {
            1 + self.len().div_ceil(8)
        } else {
            2
        };
        owner.reserve_young(need);
        let (bin_w, overflow) = owner
            .with_heap_mut(|h| alloc_binary_raw(h, self))
            .expect("valid RegionOwner slice in encode_to_owner");
        debug_assert!(
            overflow.is_none(),
            "reserved young space must satisfy binary allocation without overflow"
        );
        bin_w
    }
}

impl BeamEncode for Vec<u8> {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        self.as_slice().encode_to_owner(owner)
    }
}

impl<'a, 'turn> BeamDecode<'a, 'turn> for Vec<u8> {
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        Some(read_binary(read, word)?.as_slice().to_vec())
    }
}

impl<A: BeamEncode, B: BeamEncode> BeamEncode for (A, B) {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        let wa = self.0.encode_to_owner(owner);
        let wb = self.1.encode_to_owner(owner);
        owner.reserve_young(3);
        let idx = owner.young_top;
        owner.young[idx] = RawWord::tuple_header(2);
        owner.young[idx + 1] = wa;
        owner.young[idx + 2] = wb;
        owner.young_top = idx + 3;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    }
}

impl<'a, 'turn, A: BeamDecode<'a, 'turn>, B: BeamDecode<'a, 'turn>> BeamDecode<'a, 'turn>
    for (A, B)
{
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        if word.raw().tag() != TAG_TUPLE {
            return None;
        }
        let s = read.space_slice(word.raw().0);
        let idx = word.raw().ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
            return None;
        }
        let a = A::decode_from_turn(read, read.tuple_element_1based(word, 1)?)?;
        let b = B::decode_from_turn(read, read.tuple_element_1based(word, 2)?)?;
        Some((a, b))
    }
}

impl<A: BeamEncode, B: BeamEncode, C: BeamEncode> BeamEncode for (A, B, C) {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        let wa = self.0.encode_to_owner(owner);
        let wb = self.1.encode_to_owner(owner);
        let wc = self.2.encode_to_owner(owner);
        owner.reserve_young(4);
        let idx = owner.young_top;
        owner.young[idx] = RawWord::tuple_header(3);
        owner.young[idx + 1] = wa;
        owner.young[idx + 2] = wb;
        owner.young[idx + 3] = wc;
        owner.young_top = idx + 4;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    }
}

impl<'a, 'turn, A, B, C> BeamDecode<'a, 'turn> for (A, B, C)
where
    A: BeamDecode<'a, 'turn>,
    B: BeamDecode<'a, 'turn>,
    C: BeamDecode<'a, 'turn>,
{
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        if word.raw().tag() != TAG_TUPLE {
            return None;
        }
        let s = read.space_slice(word.raw().0);
        let idx = word.raw().ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 3 {
            return None;
        }
        let a = A::decode_from_turn(read, read.tuple_element_1based(word, 1)?)?;
        let b = B::decode_from_turn(read, read.tuple_element_1based(word, 2)?)?;
        let c = C::decode_from_turn(read, read.tuple_element_1based(word, 3)?)?;
        Some((a, b, c))
    }
}

impl<T: BeamEncode> BeamEncode for Vec<T> {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        let mut encoded = Vec::with_capacity(self.len());
        for item in self {
            encoded.push(item.encode_to_owner(owner));
        }
        let mut list = RawWord::nil();
        owner.reserve_young(encoded.len() * 2);
        for w in encoded.into_iter().rev() {
            let idx = owner.young_top;
            owner.young[idx] = w;
            owner.young[idx + 1] = list;
            owner.young_top = idx + 2;
            list = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
        }
        list
    }
}

impl<'a, 'turn, T: BeamDecode<'a, 'turn>> BeamDecode<'a, 'turn> for Vec<T> {
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        let mut out = Vec::new();
        let mut cur = word;
        while cur.raw().tag() == TAG_CONS {
            let (h, t) = read.as_cons(cur)?;
            out.push(T::decode_from_turn(read, h)?);
            cur = t;
        }
        if cur.raw().is_nil() { Some(out) } else { None }
    }
}

impl<T: BeamEncode, E: BeamEncode> BeamEncode for Result<T, E> {
    fn encode_to_owner(&self, owner: &mut RegionOwner) -> RawWord {
        match self {
            Ok(v) => (RawWord::atom(ATOM_OK), v.encode_to_owner(owner)).encode_to_owner(owner),
            Err(e) => (RawWord::atom(ATOM_ERROR), e.encode_to_owner(owner)).encode_to_owner(owner),
        }
    }
}

impl<'a, 'turn, T: BeamDecode<'a, 'turn>, E: BeamDecode<'a, 'turn>> BeamDecode<'a, 'turn>
    for Result<T, E>
{
    fn decode_from_turn(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        if word.raw().tag() != TAG_TUPLE {
            return None;
        }
        let s = read.space_slice(word.raw().0);
        let idx = word.raw().ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
            return None;
        }
        let tag_atom = read.tuple_element_1based(word, 1)?.as_atom()?;
        let payload = read.tuple_element_1based(word, 2)?;
        match tag_atom {
            ATOM_OK => Some(Ok(T::decode_from_turn(read, payload)?)),
            ATOM_ERROR => Some(Err(E::decode_from_turn(read, payload)?)),
            _ => None,
        }
    }
}

/// Lock-free keys-tuple field-offset inline cache for decoding Rust structs from
/// BEAM `FlatMap`s / Elixir `%Struct{}` maps without hashing.
///
/// A hit is a constant-time check of the cached keys tuple, slot, and key; a miss
/// scans the map's keys tuple linearly and caches the slot it finds. Other map
/// shapes are declined.
pub struct FlatMapFieldCache {
    packed: AtomicU64,
}

impl Default for FlatMapFieldCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FlatMapFieldCache {
    pub const fn new() -> Self {
        Self {
            packed: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn get_atom_field<'a, 'turn>(
        &self,
        read: &'a TurnRead<'a, 'turn>,
        map_word: BrandWord<'turn>,
        field_atom: u32,
    ) -> Option<BrandWord<'turn>> {
        let raw = map_word.raw();
        if raw.tag() != TAG_BOXED {
            return None;
        }
        let s = read.space_slice(raw.0);
        let idx = raw.ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_FLATMAP {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        let kt = *s.get(idx + 1)?;
        if kt.tag() != TAG_TUPLE {
            return None;
        }
        let ks = read.space_slice(kt.0);
        let kt_idx = kt.ptr_index();
        if (ks.get(kt_idx)?.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let target_key = RawWord::atom(field_atom);

        let cached = self.packed.load(Ordering::Relaxed);
        if cached != 0 && (cached >> 16) == (kt.0 & 0xFFFF_FFFF_FFFF) {
            let slot = (cached & 0xFFFF) as usize;
            if slot < arity && ks.get(kt_idx + 1 + slot) == Some(&target_key) {
                return Some(BrandWord::from_raw_unchecked_brand(*s.get(idx + 2 + slot)?));
            }
        }

        let keys = ks.get(kt_idx + 1..kt_idx + 1 + arity)?;
        let slot = keys.iter().position(|&k| k == target_key)?;
        let new_packed = ((kt.0 & 0xFFFF_FFFF_FFFF) << 16) | ((slot as u64) & 0xFFFF);
        self.packed.store(new_packed, Ordering::Relaxed);
        Some(BrandWord::from_raw_unchecked_brand(*s.get(idx + 2 + slot)?))
    }
}

// ============================================================================
// 2. Unified Cross-Language `ActivationStack` & `CallWait` (`apply` / `#[bif]`)
// ============================================================================

/// Maximum nested cross-language activation depth (`BEAM <-> Native`) on one `Actor`.
pub const MAX_ACTIVATION_DEPTH: usize = 64;

static NEXT_ACTIVATION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_NATIVE_SLEEP_SEQ: AtomicU32 = AtomicU32::new(1);

/// Allocates a non-zero monotonic activation identifier for a native execution frame.
#[inline]
pub fn alloc_activation_id() -> u64 {
    NEXT_ACTIVATION_ID.fetch_add(1, Ordering::Relaxed)
}

/// Allocates a non-zero monotonic sequence tag (`aux`) for `TIMER_KIND_NATIVE_SLEEP`
/// wheel entries, skipping `0` on `u32` wraparound so active and parked native sleep
/// timers cannot collide.
#[inline]
pub fn alloc_native_sleep_seq() -> u32 {
    loop {
        let seq = NEXT_NATIVE_SLEEP_SEQ.fetch_add(1, Ordering::Relaxed);
        if seq != 0 {
            return seq;
        }
    }
}

/// Result delivered back to a suspended Rust activation when its same-pid `.beam` call completes.
#[derive(Clone, Debug)]
pub enum BoundaryOutcome {
    Returned(RawWord),
    Caught {
        class: RawWord,
        reason: RawWord,
        stacktrace: RawWord,
    },
}

/// Detached caught BEAM exception preserving class, reason, and symbolic `X2` stacktrace.
#[derive(Clone, Debug)]
pub struct CaughtBeamException {
    pub class: RawWord,
    pub reason: DetachedTerm,
    pub stacktrace: DetachedTerm,
}

/// Request from a Rust home to invoke a `.beam` `M:F(Args)` on the **exact same `Pid`**.
#[derive(Clone, Debug)]
pub struct BeamApplyRequest {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub args: Vec<RawWord>,
    pub catch_exceptions: bool,
}

/// How a parked `BeamHome` resumes once its child native activation returns normally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallSiteCompletion {
    NextInsn { ret_pc: u32 },
    TailReturn,
}

/// Call-site origin kind governing fresh native-error `[M, F, Args, Info]` stacktrace framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeCallSiteKind {
    ExportBif {
        error_info_module: Option<&'static str>,
    },
    PrivateNifStub,
    CapturedFun,
}

/// Committed BEAM call-site metadata saved when entering a same-pid native activation.
pub struct CommittedCallSite {
    pub callee_mfa: (u32, u32, u8),
    pub caller_mod_id: u32,
    pub call_pc: u32,
    pub completion: CallSiteCompletion,
    pub site_kind: NativeCallSiteKind,
    /// GC-rooted raw argument words for fresh native-origin `[M, F, Args, Info]` frames.
    pub orig_args: dreamvm_core_heap::ProcWordVec,
}

/// Saved `(session, call_time_current, call_memory_current)` cursor state for a parked
/// `BeamHome`, preventing native or child `apply` time/allocations from being charged to
/// the parent MFA.
pub type SavedProfileCurrent = (Option<i64>, Option<(u32, u32, u8)>, Option<(u32, u32, u8)>);

/// Parked `BeamHome` caller frame on [`crate::ColdSuspendedState::caller_frames`].
#[cfg(feature = "beam")]
pub struct ParkedBeamActivation {
    pub beam: crate::BeamHome,
    /// Moved via `mem::take` so child BEAM activations starting at `call_depth == 0`
    /// never collide with outer `return_from` / `exception_from` / `Profile` hooks.
    pub return_trace_frames: Vec<crate::ReturnTraceHook, crate::OriginAlloc<crate::Processes>>,
    /// Saved `call_time` / `call_memory` active MFAs settled before entering the native frame.
    pub saved_profile_currents: Vec<SavedProfileCurrent, crate::OriginAlloc<crate::Processes>>,
    pub call_site: CommittedCallSite,
    /// Optional completion slot written by an async/reentrant native callee before completing.
    pub outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
}

/// Parked native (`Async`, `Fiber`, `Thread`, `Service`) caller frame on
/// [`crate::ColdSuspendedState::caller_frames`].
pub struct ParkedNativeActivation {
    pub activation_id: u64,
    pub home_tag: HomeTag,
    pub native: ExecutionHome,
    pub mfa: (u32, u32, u8),
    pub boundary_kind: crate::BoundaryKind,
    pub suppress_in_beam_trace: bool,
    pub wake_pending: bool,
    pub catch_beam_exceptions: bool,
    /// Owned child return or symbolic `X2` exception awaiting consumption on the
    /// native activation's next turn (traced by `Actor::with_all_roots` & `GcRoots`).
    pub pending_resume: Option<BoundaryOutcome>,
}

impl ParkedNativeActivation {
    #[inline]
    #[must_use]
    pub const fn boundary_marker(&self) -> crate::BoundaryMarker {
        crate::BoundaryMarker {
            mod_atom: self.mfa.0,
            fun_atom: self.mfa.1,
            arity: self.mfa.2,
            kind: self.boundary_kind,
            home_tag: self.home_tag as u8,
            suppress_in_beam_trace: self.suppress_in_beam_trace,
            _pad: [0; 4],
        }
    }
}

/// One parked caller frame on [`crate::ColdSuspendedState::caller_frames`].
pub enum ParkedActivation {
    #[cfg(feature = "beam")]
    Beam(ParkedBeamActivation),
    Native(ParkedNativeActivation),
}

/// Outcome written by a same-pid native activation (`Node::fun_async` or reentrant `#[bif]`)
/// before returning to its parked `BeamHome` caller.
#[derive(Clone, Debug)]
pub enum AsyncFunOutcome {
    Returned(crate::DetachedTerm),
    Raised {
        class_atom: u32,
        reason: crate::DetachedTerm,
        /// Present when rethrowing a caught `BeamRaised` (`X2` preserved verbatim);
        /// `None` when raising a fresh native-origin exception or panic.
        stacktrace: Option<crate::DetachedTerm>,
        error_info_module: Option<&'static str>,
    },
}

/// Type-erased starter constructing an `AsyncFutureHome` bound to the invoking `Actor`'s `Pid`.
pub type BoxedAsyncFunFactory = Box<
    dyn FnOnce(
            RawWord,
            Arc<crate::PidSlotDirectory>,
            Arc<Mutex<Option<AsyncFunOutcome>>>,
        ) -> Box<AsyncFutureHome>
        + Send,
>;

/// Native execution home payload staged during a BEAM turn and committed on `SchedulerShard`
/// strictly after engine register/frame writeback completes.
pub enum NativeEntryPayload {
    AsyncFun {
        factory: BoxedAsyncFunFactory,
    },
    ReadyHome {
        home_tag: HomeTag,
        home: ExecutionHome,
        outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
    },
}

/// Turn-context staged transition from `BeamHome` into a same-pid native activation,
/// committed on `SchedulerShard` when the turn exits with [`crate::TurnKind::EnterNative`].
pub struct StagedNativeEntry {
    pub call_site: CommittedCallSite,
    pub payload: NativeEntryPayload,
}

// ============================================================================
// 3. Home 1 — `AsyncFutureHome` + Demand-Driven `RecvDemand` + `CallWait`
// ============================================================================

const REQ_STATE_QUEUED: u8 = 0;
const REQ_STATE_ACTIVE: u8 = 1;
const REQ_STATE_COMPLETED: u8 = 2;
const REQ_STATE_CANCELLED: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct RetiredRequest {
    pub alias_ref: u64,
    pub mon_ref: u64,
    pub target_pid: RawWord,
}

/// The time left until `deadline`, zero once it has passed.
fn time_until(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// When a `$gen_call` stops waiting for its reply.
///
/// On the real clock the deadline is fixed when the call starts, so encoding the request
/// and waiting for the scheduler to send it count against the caller's timeout. On a
/// virtual clock the timeout starts when the scheduler sends the request, so host time
/// never changes a simulated call's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallDeadline {
    /// Wait until the server replies or exits.
    Infinite,
    /// A point on the host's real clock.
    At(Instant),
    /// A point on the host's real clock that the calling host thread watches itself. The
    /// scheduler refuses to send the request past it, but arms no timer for the reply.
    HostWatched(Instant),
    /// Timer-wheel milliseconds from when the scheduler sends the request. `0` has
    /// already expired.
    RelativeMs(u64),
}

impl CallDeadline {
    /// The real-clock deadline `timeout` from now. [`Duration::MAX`] means no deadline.
    #[must_use]
    pub fn from_timeout(timeout: Duration) -> Self {
        if timeout == Duration::MAX {
            Self::Infinite
        } else {
            Self::At(crate::instant_after(timeout))
        }
    }

    /// The deadline of a call on a scheduler whose clock is virtual (`virtual_clock`) or
    /// real. [`Duration::MAX`] means no deadline.
    #[must_use]
    pub fn for_clock(timeout: Duration, virtual_clock: bool) -> Self {
        if virtual_clock && timeout != Duration::MAX {
            Self::RelativeMs(crate::duration_to_ms_ceil(timeout))
        } else {
            Self::from_timeout(timeout)
        }
    }

    /// Whether the deadline has passed at `now`.
    #[must_use]
    pub fn is_expired(self, now: Instant) -> bool {
        match self {
            Self::Infinite => false,
            Self::At(deadline) | Self::HostWatched(deadline) => now >= deadline,
            Self::RelativeMs(ms) => ms == 0,
        }
    }

    /// The time left now for a scheduler timer: `None` once the deadline has passed,
    /// `Some(None)` when the call needs no timer.
    #[must_use]
    #[allow(clippy::option_option)]
    pub fn remaining_or_expired(self) -> Option<Option<Duration>> {
        match self {
            Self::Infinite => Some(None),
            Self::At(deadline) => {
                let remaining = time_until(deadline);
                (!remaining.is_zero()).then_some(Some(remaining))
            }
            Self::HostWatched(deadline) => (Instant::now() < deadline).then_some(None),
            Self::RelativeMs(ms) => (ms != 0).then(|| Some(Duration::from_millis(ms))),
        }
    }
}

/// Error outcome of a shard-managed `$gen_call` (`CallWaitEntry`).
#[derive(Clone, Debug)]
pub enum CallWaitErr {
    Down(DetachedTerm),
    Timeout,
}

/// Outcome delivered to a [`CallWaitSink`] when a shard-owned `CallWaitEntry` retires.
#[derive(Clone, Debug)]
pub enum CallWaitOutcome {
    Reply(DetachedTerm),
    Down(DetachedTerm),
    Timeout,
}

/// Destination sink notified when a shard-owned [`CallWaitEntry`] completes or times out.
pub enum CallWaitSink {
    Async(Arc<RequestCancelCell>),
    Fiber { activation_id: u64 },
    Thread(Arc<ThreadBridge>),
}

/// Shard-owned pre-mailbox `$gen_call` waiter stored in [`crate::ColdSuspendedState::call_waits`].
pub struct CallWaitEntry {
    pub seq: u32,
    pub atom_alias: u32,
    pub alias_ref: u64,
    pub mon_ref: u64,
    pub target_pid: RawWord,
    pub activation_id: u64,
    pub timer_token: crate::TimerToken,
    pub sink: CallWaitSink,
}

impl CallWaitEntry {
    pub fn deliver(self, outcome: CallWaitOutcome, actor: &mut crate::Actor) {
        self.sink.deliver(outcome, actor);
    }
}

impl CallWaitSink {
    /// Hands `outcome` to the activation of `actor` that waits for it.
    pub fn deliver(self, outcome: CallWaitOutcome, actor: &mut crate::Actor) {
        match self {
            CallWaitSink::Async(cell) => match outcome {
                CallWaitOutcome::Reply(val) => {
                    let _ = cell.complete_ok(val);
                }
                CallWaitOutcome::Down(reason) => {
                    let _ = cell.complete_down(reason);
                }
                CallWaitOutcome::Timeout => {
                    let _ = cell.complete_timeout();
                }
            },
            CallWaitSink::Fiber { activation_id } => {
                actor.deliver_fiber_call_outcome(activation_id, outcome);
            }
            CallWaitSink::Thread(bridge) => {
                bridge.push_call_outcome(outcome);
            }
        }
    }
}

pub struct RequestCancelCell {
    state: AtomicU8,
    pub alias_ref: u64,
    pub mon_ref: u64,
    pub target_pid: RawWord,
    reply_slot: Mutex<Option<Result<DetachedTerm, CallWaitErr>>>,
    retired_sink: Arc<Mutex<Vec<RetiredRequest>>>,
    external_poke: Option<Waker>,
}

impl RequestCancelCell {
    /// Transitions a queued `StartCall` to `ACTIVE`. Returns `false` if the
    /// `PendingRequest` was already dropped before the driver admitted it.
    pub fn try_activate(&self) -> bool {
        self.state
            .compare_exchange(
                REQ_STATE_QUEUED,
                REQ_STATE_ACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub fn complete_ok(&self, val: DetachedTerm) -> bool {
        if self
            .state
            .compare_exchange(
                REQ_STATE_ACTIVE,
                REQ_STATE_COMPLETED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            *self
                .reply_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Ok(val));
            if let Some(poke) = &self.external_poke {
                poke.wake_by_ref();
            }
            true
        } else {
            false
        }
    }

    pub fn complete_down(&self, reason: DetachedTerm) -> bool {
        if self
            .state
            .compare_exchange(
                REQ_STATE_ACTIVE,
                REQ_STATE_COMPLETED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            *self
                .reply_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Err(CallWaitErr::Down(reason)));
            if let Some(poke) = &self.external_poke {
                poke.wake_by_ref();
            }
            true
        } else {
            false
        }
    }

    pub fn complete_timeout(&self) -> bool {
        if self
            .state
            .compare_exchange(
                REQ_STATE_ACTIVE,
                REQ_STATE_COMPLETED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            *self
                .reply_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Err(CallWaitErr::Timeout));
            if let Some(poke) = &self.external_poke {
                poke.wake_by_ref();
            }
            true
        } else {
            false
        }
    }
}

/// Drop-safe `$gen_call` future: dropping `PendingRequest` before completion atomically
/// marks `RequestCancelCell` `CANCELLED`. If the driver has not yet admitted the queued
/// `StartCall`, it is dropped without installing an alias or monitor. If already
/// admitted, drop queues a `RetiredRequest` (and wakes an external driver); the owning
/// `Actor`'s driver later drains that queue, deactivating the alias, demonitoring
/// `target_pid`, and flushing a matching `'DOWN'` already in the mailbox. A late reply
/// sent as an ordinary message to the pid can still arrive afterwards.
pub struct PendingRequest {
    cell: Arc<RequestCancelCell>,
}

impl Future for PendingRequest {
    type Output = Result<DetachedTerm, CallWaitErr>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(res) = self
            .cell
            .reply_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            Poll::Ready(res)
        } else {
            Poll::Pending
        }
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        loop {
            match self.cell.state.load(Ordering::Acquire) {
                REQ_STATE_QUEUED => {
                    if self
                        .cell
                        .state
                        .compare_exchange(
                            REQ_STATE_QUEUED,
                            REQ_STATE_CANCELLED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        return;
                    }
                }
                REQ_STATE_ACTIVE => {
                    if self
                        .cell
                        .state
                        .compare_exchange(
                            REQ_STATE_ACTIVE,
                            REQ_STATE_CANCELLED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        self.cell
                            .retired_sink
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(RetiredRequest {
                                alias_ref: self.cell.alias_ref,
                                mon_ref: self.cell.mon_ref,
                                target_pid: self.cell.target_pid,
                            });
                        if let Some(poke) = &self.cell.external_poke {
                            poke.wake_by_ref();
                        }
                        return;
                    }
                }
                _ => return,
            }
        }
    }
}

/// Wakes a specific native activation (`(pid, activation_id)`) without clobbering
/// outer/inner BEAM timers or `parked_on_busy_port`.
struct AsyncTaskWaker {
    dir: Arc<crate::kernel::PidSlotDirectory>,
    /// The actor's pid word; it follows [`AsyncFutureHome::set_pid`].
    pid: AtomicU64,
    activation_id: u64,
}

impl Wake for AsyncTaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let _ = self.dir.send_signal(
            RawWord(self.pid.load(Ordering::Acquire)),
            crate::kernel::SignalEnvelope::WakeActivation {
                activation_id: self.activation_id,
            },
        );
    }
}

/// Why a pool refused to spawn a Rust home.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnRefusal {
    /// The VM is at its process limit (`+P`).
    ProcessLimit,
    /// No thread-tier permit became free in time.
    ThreadPoolExhausted,
}

/// A link, monitor, or exit signal a Rust home asks its driver to send.
///
/// It travels in the same queue as the home's messages, so signals from one
/// process keep their order as OTP requires. The driver also records links and
/// monitors on the sending actor.
#[derive(Debug)]
pub enum ProcessEffect {
    Link {
        target: RawWord,
    },
    Unlink {
        target: RawWord,
    },
    Monitor {
        target: RawWord,
        monitor_ref: u64,
    },
    Demonitor {
        target: RawWord,
        monitor_ref: u64,
    },
    Exit {
        target: RawWord,
        reason: DetachedTerm,
    },
}

/// Demand filter registered by an active receive future on [`AsyncFutureHome`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvFilter {
    /// Matches any unread mailbox message in FIFO order.
    Any,
    /// Matches only OTP `{system, From, Req}` or `{'EXIT', Parent, Reason}` while `sys:suspend` is active.
    SysOrParentExit {
        parent: Option<RawWord>,
        atom_system: u32,
        atom_exit: u32,
    },
}

impl RecvFilter {
    #[inline]
    pub fn matches(self, heap: &RegionOwner, msg: RawWord) -> bool {
        match self {
            Self::Any => true,
            Self::SysOrParentExit {
                parent,
                atom_system,
                atom_exit,
            } => is_sys_or_parent_exit_word(heap, msg, parent, atom_system, atom_exit),
        }
    }
}

/// Returns `true` when `msg` is `{system, {_, _}, _}` or `{'EXIT', Parent, _}`.
pub fn is_sys_or_parent_exit_word(
    heap: &RegionOwner,
    msg: RawWord,
    parent: Option<RawWord>,
    atom_system: u32,
    atom_exit: u32,
) -> bool {
    if msg.tag() != TAG_TUPLE {
        return false;
    }
    heap.with_turn_read(msg, |read, bw| {
        let s = read.space_slice(msg.0);
        let idx = msg.ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 3 {
            return Some(false);
        }
        let tag_atom = s.get(idx + 1)?.as_atom()?;
        if tag_atom == atom_system {
            let from_bw = read.tuple_element_1based(bw, 2)?;
            return Some(is_tuple_of_arity(read, from_bw.raw(), 2));
        }
        if let Some(p) = parent
            && tag_atom == atom_exit
        {
            return Some(s.get(idx + 2) == Some(&p));
        }
        Some(false)
    })
    .flatten()
    .unwrap_or(false)
}

pub enum AsyncDriverCommand {
    /// A message to `to`: a pid, or the process a registered name named.
    Send {
        to: SentTo,
        payload: DetachedTerm,
    },
    /// A message to a process alias, such as a `gen_server` call's reply.
    AliasSend {
        alias_ref: u64,
        payload: DetachedTerm,
    },
    Effect(ProcessEffect),
    StartCall {
        target: RawWord,
        req_payload: DetachedTerm,
        deadline: CallDeadline,
        cell: Arc<RequestCancelCell>,
    },
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
    },
    /// Reads, or with a value replaces, `key` in the process dictionary; the
    /// previous value comes back to the body as sequence `seq`.
    Pdict {
        key: RawWord,
        value: Option<DetachedTerm>,
        seq: u64,
    },
    /// Reads, or with a value replaces, any compound [`DetachedTerm`] `key` in
    /// the process dictionary using BEAM exact equality (`=:=`).
    PdictExact {
        key: DetachedTerm,
        value: Option<DetachedTerm>,
        seq: u64,
    },
}

/// Turn-scoped actor mailbox + heap lent into `AsyncSharedMailbox` ONLY while
/// `AsyncFutureHome::poll_future_with_mailbox` runs on the owning scheduler shard,
/// enabling zero-eager-drain synchronous `try_recv` and single-dequeue `AsyncRecv::poll`
/// in 100% `#![forbid(unsafe_code)]` Rust.
struct TurnMailboxCustody {
    mailbox: crate::MailboxQueue,
    heap: RegionOwner,
    msg_head: u32,
    save_cursor: u32,
    popped_traces: Vec<(RawWord, crate::MessageCausalToken)>,
}

struct AsyncSharedMailbox {
    self_pid: RawWord,
    commands: VecDeque<AsyncDriverCommand>,
    turn_custody: Option<TurnMailboxCustody>,
    recv_next: u64,
    recv_demands: Vec<(u64, RecvFilter)>,
    external_ready_ids: Vec<u64>,
    external_mailbox_empty: bool,
    external_try_pop_filter: Option<RecvFilter>,
    external_try_pop_done: bool,
    external_try_pop_result: Option<DetachedTerm>,
    sleeps: SleepRequests,
    /// Next monotonic ID assigned to a same-pid [`ApplyBeam`] future.
    apply_next: u64,
    /// FIFO queue of pending same-pid [`ApplyBeam`] requests waiting for the
    /// active apply (if any) to complete.
    apply_queue: VecDeque<(u64, AsyncDriverCommand)>,
    /// ID of the single same-pid [`ApplyBeam`] currently running on this actor.
    apply_running: Option<u64>,
    /// Completed same-pid [`ApplyBeam`] outcomes keyed by request ID.
    apply_results: Vec<(u64, ApplyOutcome)>,
    /// The sequence of the next [`AsyncHandle::pdict`], which pairs its result
    /// with its command.
    pdict_next: u64,
    /// Completed [`AsyncHandle::pdict`] / [`AsyncHandle::pdict_exact`] results by
    /// sequence; entries for dropped futures are removed or ignored on delivery.
    pdict_results: Vec<(u64, Option<DetachedTerm>)>,
    /// Sequences of in-flight pdict futures dropped before their reply arrived.
    pdict_cancelled: Vec<u64>,
    /// Tracks an unsatisfied `AsyncRecv::poll` from the current turn even if a
    /// `poll_fn` wrapper dropped the temporary `AsyncRecv` before returning `Pending`.
    turn_unsatisfied_recv: Option<RecvFilter>,
    /// `Arc::strong_count(&waker_state)` recorded if the last `AsyncRecv` dropped in-turn,
    /// allowing detection of a subsequent external future cloning `cx.waker()`.
    turn_waker_count_at_recv_drop: Option<usize>,
    /// Set when the body runs on a caller's executor rather than the scheduler.
    external: Option<ExternalSide>,
}

/// The body's sleeps as its driver sees them: new ones to time, dropped ones
/// to stop timing, and fired ones their futures have not observed yet.
#[derive(Default)]
struct SleepRequests {
    next_id: u64,
    /// `(id, delay_ms)` of sleeps armed since the driver last looked.
    armed: Vec<(u64, u64)>,
    cancelled: Vec<u64>,
    fired: Vec<u64>,
}

/// The caller's side of an externally polled async home.
struct ExternalSide {
    /// The caller's waker, woken after each scheduler turn of this home.
    waker: Option<Waker>,
    /// Schedules a turn so the driver drains newly queued commands.
    poke: Waker,
    /// Synchronizes synchronous `try_recv()` calls made from an external host executor.
    try_pop_cvar: Arc<Condvar>,
    /// The body returned; the scheduler-side future completes.
    finished: bool,
    /// The actor is gone; the body can no longer use its process.
    closed: bool,
}

/// Ergonomic handle lent into `Future`-based `AsyncFutureHome` actors.
#[derive(Clone)]
pub struct AsyncHandle {
    inner: Arc<Mutex<AsyncSharedMailbox>>,
    retired_sink: Arc<Mutex<Vec<RetiredRequest>>>,
    waker_state: Arc<AsyncTaskWaker>,
}

impl AsyncHandle {
    pub fn self_pid(&self) -> RawWord {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .self_pid
    }

    pub fn activation_id(&self) -> u64 {
        self.waker_state.activation_id
    }

    /// Queues `command` for the driver; an external home also asks for a turn.
    fn push_command(&self, command: AsyncDriverCommand) {
        self.update_and_poke(|g| g.commands.push_back(command));
    }

    /// Applies `update` to the shared state; an external home also asks for
    /// a turn so its driver sees the change.
    fn update_and_poke(&self, update: impl FnOnce(&mut AsyncSharedMailbox)) {
        let poke = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            update(&mut g);
            g.external.as_ref().map(|side| side.poke.clone())
        };
        if let Some(poke) = poke {
            poke.wake();
        }
    }

    pub fn send(&self, to: SentTo, payload: DetachedTerm) {
        self.push_command(AsyncDriverCommand::Send { to, payload });
    }

    pub fn alias_send(&self, alias_ref: u64, payload: DetachedTerm) {
        self.push_command(AsyncDriverCommand::AliasSend { alias_ref, payload });
    }

    pub fn effect(&self, effect: ProcessEffect) {
        self.push_command(AsyncDriverCommand::Effect(effect));
    }

    /// Registers the caller's waker on an external home; the next scheduler
    /// turn of this home, or its termination, wakes it.
    pub fn set_external_waker(&self, waker: &Waker) {
        if let Some(side) = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .external
            .as_mut()
        {
            side.waker = Some(waker.clone());
        }
    }

    /// Whether the actor behind an external home has terminated.
    pub fn is_closed(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .external
            .as_ref()
            .is_some_and(|side| side.closed)
    }

    /// Ends an external home normally once its body has returned. Commands
    /// queued before it still run first.
    pub fn finish(&self) {
        let poke = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .external
            .as_mut()
            .map(|side| {
                side.finished = true;
                side.poke.clone()
            });
        if let Some(poke) = poke {
            poke.wake();
        }
    }

    /// Pops the next unread message directly from `Actor::mailbox` without waiting.
    pub fn try_recv(&self) -> Option<DetachedTerm> {
        self.try_recv_filtered(RecvFilter::Any)
    }

    fn try_recv_filtered(&self, filter: RecvFilter) -> Option<DetachedTerm> {
        let (poke, cvar, pid) = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(custody) = g.turn_custody.as_mut() {
                let heap_ref = &custody.heap;
                let (msg, ctok) = custody.mailbox.pop_matching_with_causal(
                    &mut custody.msg_head,
                    &mut custody.save_cursor,
                    |w| filter.matches(heap_ref, w),
                )?;
                custody.popped_traces.push((msg, ctok));
                return Some(DetachedTerm::from_owner(&mut custody.heap, msg));
            }
            let pid = g.self_pid;
            let side = g.external.as_ref()?;
            if side.closed {
                return None;
            }
            let slot = self.waker_state.dir.slot_for_pid(pid)?;
            let (sched_id, _, _) = pid.as_pid()?;
            let worker_live = self
                .waker_state
                .dir
                .shards
                .get(sched_id as usize)
                .is_some_and(|sh| sh.is_worker_started());
            let bits = slot.proc_flags_bits.load(Ordering::Acquire);
            if !worker_live
                || !self.waker_state.dir.is_alive(pid)
                || (bits & crate::PROC_FLAG_SUSPENDED) != 0
                || (g.external_mailbox_empty
                    && slot.msg_queue_len.load(Ordering::Acquire) == 0
                    && !slot.has_pending_signals()
                    && !slot.is_folding_signals())
            {
                return None;
            }
            let pair = (side.poke.clone(), Arc::clone(&side.try_pop_cvar), pid);
            g.external_try_pop_filter = Some(filter);
            g.external_try_pop_done = false;
            g.external_try_pop_result = None;
            pair
        };
        poke.wake();
        let slot = self.waker_state.dir.slot_for_pid(pid);
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        while !g.external_try_pop_done
            && !g.external.as_ref().is_some_and(|side| side.closed)
            && self.waker_state.dir.is_alive(pid)
            && slot.as_ref().is_some_and(|s| {
                (s.proc_flags_bits.load(Ordering::Acquire) & crate::PROC_FLAG_SUSPENDED) == 0
            })
        {
            g = cvar
                .wait_timeout(g, Duration::from_millis(2))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        g.external_try_pop_filter = None;
        g.external_try_pop_done = false;
        g.external_try_pop_result.take()
    }

    /// Awaits the next unread mailbox message via explicit `RecvDemand` (dropped futures
    /// disarm demand without popping).
    pub fn recv(&self) -> AsyncRecv<'_> {
        self.recv_filtered(RecvFilter::Any)
    }

    /// Awaits only OTP `{system, From, Req}` or `{'EXIT', Parent, Reason}` messages while
    /// `sys:suspend` is active, leaving all other mailbox messages untouched in FIFO order.
    pub fn recv_sys_or_parent_exit(
        &self,
        parent: Option<RawWord>,
        atom_system: u32,
        atom_exit: u32,
    ) -> AsyncRecv<'_> {
        self.recv_filtered(RecvFilter::SysOrParentExit {
            parent,
            atom_system,
            atom_exit,
        })
    }

    pub fn recv_filtered(&self, filter: RecvFilter) -> AsyncRecv<'_> {
        AsyncRecv {
            handle: self,
            filter,
            id: None,
            finished: false,
        }
    }

    /// Waits `delay_ms` on the scheduler's timer wheel. Each sleep is timed
    /// on its own, and dropping one before it fires stops its timer.
    pub fn sleep_ms(&self, delay_ms: u64) -> Sleep<'_> {
        Sleep {
            handle: self,
            delay_ms,
            id: None,
            fired: false,
        }
    }

    /// Starts an OTP `$gen_call` (`{'$gen_call', {self(), [alias | AliasRef]}, req}`)
    /// backed by a shard-owned `CallWaitEntry` (`monitor` + one-shot `alias`).
    pub fn call_gen_server(&self, target: RawWord, req_payload: DetachedTerm) -> PendingRequest {
        self.call_gen_server_timeout(target, req_payload, CallDeadline::Infinite)
    }

    /// [`Self::call_gen_server`] with a deadline on the shard's `LocalTimerWheel`. A call
    /// whose deadline passes before the scheduler starts it times out without being sent.
    pub fn call_gen_server_timeout(
        &self,
        target: RawWord,
        req_payload: DetachedTerm,
        deadline: CallDeadline,
    ) -> PendingRequest {
        let (self_pid, external_poke) = {
            let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (
                g.self_pid,
                g.external.as_ref().map(|side| side.poke.clone()),
            )
        };
        let cell = Arc::new(RequestCancelCell {
            state: AtomicU8::new(REQ_STATE_QUEUED),
            alias_ref: self
                .waker_state
                .dir
                .pack_local_alias_ref(self_pid, true, false),
            mon_ref: alloc_kernel_ref_id(),
            target_pid: target,
            reply_slot: Mutex::new(None),
            retired_sink: Arc::clone(&self.retired_sink),
            external_poke,
        });
        self.update_and_poke(|g| {
            if g.recv_demands.is_empty() {
                g.turn_unsatisfied_recv = None;
                g.turn_waker_count_at_recv_drop = None;
            }
            g.commands.push_back(AsyncDriverCommand::StartCall {
                target,
                req_payload,
                deadline,
                cell: Arc::clone(&cell),
            });
        });
        PendingRequest { cell }
    }

    /// Reads `key` in this process's dictionary, first replacing its value
    /// when `value` is given, and resolves to the previous value.
    ///
    /// Overlapping pdict futures each resolve to their own operation's result.
    pub fn pdict(
        &self,
        key: RawWord,
        value: Option<DetachedTerm>,
    ) -> impl Future<Output = Option<DetachedTerm>> + '_ {
        AsyncPdictFuture {
            handle: self,
            command: Some(AsyncPdictOp::Atom { key, value }),
            seq: None,
            completed: false,
        }
    }

    /// Reads `key` in this process's dictionary using BEAM exact equality (`=:=`),
    /// first replacing its value when `value` is given, and resolves to the previous
    /// value (`None` when absent vs `Some(undefined)` when explicitly stored).
    pub fn pdict_exact(
        &self,
        key: DetachedTerm,
        value: Option<DetachedTerm>,
    ) -> impl Future<Output = Option<DetachedTerm>> + Send + '_ {
        AsyncPdictFuture {
            handle: self,
            command: Some(AsyncPdictOp::Exact { key, value }),
            seq: None,
            completed: false,
        }
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`** via
    /// `ParkedNativeActivation`; an uncaught exception's reason is the result.
    pub fn apply_beam(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: Vec<DetachedTerm>,
    ) -> impl Future<Output = DetachedTerm> + '_ {
        let apply = self.apply(mod_name, fun_name, args, false);
        async move {
            match apply.await {
                Ok(value) => value,
                Err(caught) => caught.reason,
            }
        }
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`**, catching any BEAM exception.
    pub fn apply_beam_caught(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: Vec<DetachedTerm>,
    ) -> ApplyBeam<'_> {
        self.apply(mod_name, fun_name, args, true)
    }

    fn apply(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
    ) -> ApplyBeam<'_> {
        ApplyBeam {
            handle: self,
            command: Some(AsyncDriverCommand::ApplyBeam {
                mod_name: mod_name.to_owned(),
                fun_name: fun_name.to_owned(),
                args,
                catch_exceptions,
            }),
            id: None,
            finished: false,
        }
    }

    /// Ends this process with an untrappable `kill`, ahead of the commands
    /// still queued, for a body that abandoned the BEAM code running as it.
    fn kill_now(&self) {
        let dir = &self.waker_state.dir;
        let pid = RawWord(self.waker_state.pid.load(Ordering::Acquire));
        let _ = dir.send_signal(
            pid,
            crate::kernel::SignalEnvelope::Exit {
                from: pid,
                reason: DetachedTerm::immediate(RawWord::atom(dir.atom_kill)),
                linked: false,
                direct_kill: true,
                seq_token: None,
            },
        );
    }
}

/// Demand-driven receive future created by [`AsyncHandle::recv`].
///
/// Dequeues at most one message from `Actor::mailbox` when polled ready. Dropping the
/// future before completion disarms its `RecvDemand` without popping any message.
pub struct AsyncRecv<'a> {
    handle: &'a AsyncHandle,
    filter: RecvFilter,
    id: Option<u64>,
    finished: bool,
}

impl Future for AsyncRecv<'_> {
    type Output = DetachedTerm;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<DetachedTerm> {
        let filter = self.filter;
        let try_external_pop = {
            let mut g = self
                .handle
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(custody) = g.turn_custody.as_mut() {
                let heap_ref = &custody.heap;
                if let Some((msg, ctok)) = custody.mailbox.pop_matching_with_causal(
                    &mut custody.msg_head,
                    &mut custody.save_cursor,
                    |w| filter.matches(heap_ref, w),
                ) {
                    custody.popped_traces.push((msg, ctok));
                    let det = DetachedTerm::from_owner(&mut custody.heap, msg);
                    if let Some(id) = self.id
                        && let Some(pos) = g.recv_demands.iter().position(|(did, _)| *did == id)
                    {
                        g.recv_demands.remove(pos);
                    }
                    g.turn_unsatisfied_recv = None;
                    g.turn_waker_count_at_recv_drop = None;
                    self.finished = true;
                    return Poll::Ready(det);
                }
            }
            if g.external.is_some() {
                let marked_ready = self
                    .id
                    .and_then(|id| g.external_ready_ids.iter().position(|&rid| rid == id))
                    .map(|pos| {
                        g.external_ready_ids.swap_remove(pos);
                    })
                    .is_some();
                marked_ready || self.id.is_none()
            } else {
                false
            }
        };
        if try_external_pop && let Some(det) = self.handle.try_recv_filtered(filter) {
            if let Some(id) = self.id {
                let mut g = self
                    .handle
                    .inner
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(pos) = g.recv_demands.iter().position(|(did, _)| *did == id) {
                    g.recv_demands.remove(pos);
                }
                if let Some(pos) = g.external_ready_ids.iter().position(|&rid| rid == id) {
                    g.external_ready_ids.swap_remove(pos);
                }
            }
            self.finished = true;
            return Poll::Ready(det);
        }
        let mut poke = None;
        {
            let mut g = self
                .handle
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            g.turn_unsatisfied_recv = Some(filter);
            g.turn_waker_count_at_recv_drop = None;
            if let Some(id) = self.id {
                if let Some((_, existing)) = g.recv_demands.iter_mut().find(|(did, _)| *did == id) {
                    *existing = filter;
                } else {
                    g.recv_demands.push((id, filter));
                    poke = g.external.as_ref().map(|side| side.poke.clone());
                }
            } else {
                let id = g.recv_next;
                g.recv_next += 1;
                self.id = Some(id);
                g.recv_demands.push((id, filter));
                poke = g.external.as_ref().map(|side| side.poke.clone());
            }
        }
        if let Some(poke) = poke {
            poke.wake();
        }
        Poll::Pending
    }
}

impl Drop for AsyncRecv<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id.filter(|_| !self.finished) else {
            return;
        };
        let mut g = self
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = g.recv_demands.iter().position(|(did, _)| *did == id) {
            g.recv_demands.remove(pos);
        }
        if let Some(pos) = g.external_ready_ids.iter().position(|&rid| rid == id) {
            g.external_ready_ids.swap_remove(pos);
        }
        if g.recv_demands.is_empty() && g.turn_unsatisfied_recv.is_some() {
            g.turn_waker_count_at_recv_drop = Some(Arc::strong_count(&self.handle.waker_state));
        }
    }
}

/// A sleep of an async home's body; see [`AsyncHandle::sleep_ms`].
pub struct Sleep<'a> {
    handle: &'a AsyncHandle,
    delay_ms: u64,
    id: Option<u64>,
    fired: bool,
}

impl Future for Sleep<'_> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        let Some(id) = self.id else {
            let delay_ms = self.delay_ms;
            let mut armed = 0;
            self.handle.update_and_poke(|g| {
                armed = g.sleeps.next_id;
                g.sleeps.next_id += 1;
                g.sleeps.armed.push((armed, delay_ms));
                if g.recv_demands.is_empty() {
                    g.turn_unsatisfied_recv = None;
                    g.turn_waker_count_at_recv_drop = None;
                }
            });
            self.id = Some(armed);
            return Poll::Pending;
        };
        let mut g = self
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(at) = g.sleeps.fired.iter().position(|&fired| fired == id) else {
            return Poll::Pending;
        };
        g.sleeps.fired.swap_remove(at);
        drop(g);
        self.fired = true;
        Poll::Ready(())
    }
}

impl Drop for Sleep<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id.filter(|_| !self.fired) else {
            return;
        };
        let mut g = self
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = g.sleeps.fired.iter().position(|&fired| fired == id) {
            g.sleeps.fired.swap_remove(at);
        } else {
            g.sleeps.cancelled.push(id);
        }
    }
}

enum AsyncPdictOp {
    Atom {
        key: RawWord,
        value: Option<DetachedTerm>,
    },
    Exact {
        key: DetachedTerm,
        value: Option<DetachedTerm>,
    },
}

struct AsyncPdictFuture<'a> {
    handle: &'a AsyncHandle,
    command: Option<AsyncPdictOp>,
    seq: Option<u64>,
    completed: bool,
}

impl Future for AsyncPdictFuture<'_> {
    type Output = Option<DetachedTerm>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let Some(seq) = this.seq else {
            // The sequence rides the command, so overlapping futures keep
            // their own pairing.
            this.handle.update_and_poke(|g| {
                if g.recv_demands.is_empty() {
                    g.turn_unsatisfied_recv = None;
                    g.turn_waker_count_at_recv_drop = None;
                }
                let taken = g.pdict_next;
                g.pdict_next += 1;
                let cmd = match this.command.take().expect("queued on the first poll only") {
                    AsyncPdictOp::Atom { key, value } => AsyncDriverCommand::Pdict {
                        key,
                        value,
                        seq: taken,
                    },
                    AsyncPdictOp::Exact { key, value } => AsyncDriverCommand::PdictExact {
                        key,
                        value,
                        seq: taken,
                    },
                };
                g.commands.push_back(cmd);
                this.seq = Some(taken);
            });
            return Poll::Pending;
        };
        let mut g = this
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let at = g.pdict_results.iter().position(|(s, _)| *s == seq);
        match at {
            Some(at) => {
                let (_, previous) = g.pdict_results.swap_remove(at);
                this.completed = true;
                Poll::Ready(previous)
            }
            None => Poll::Pending,
        }
    }
}

impl Drop for AsyncPdictFuture<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let Some(seq) = self.seq else {
            return;
        };
        let mut g = self
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = g.pdict_results.iter().position(|(s, _)| *s == seq) {
            let _ = g.pdict_results.swap_remove(at);
        } else {
            g.pdict_cancelled.push(seq);
        }
    }
}

/// A same-pid apply the body awaits.
///
/// Dropped before the driver takes it, the apply never starts. Once its BEAM
/// code runs as this process it cannot be abandoned midway, so an external
/// body that drops it then ends the process with `kill`. A scheduler-polled
/// body is not polled while the apply runs, so it drops it only with its actor.
pub struct ApplyBeam<'a> {
    handle: &'a AsyncHandle,
    command: Option<AsyncDriverCommand>,
    id: Option<u64>,
    finished: bool,
}

impl Future for ApplyBeam<'_> {
    type Output = ApplyOutcome;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(command) = self.command.take() {
            let mut assigned = 0;
            self.handle.update_and_poke(|g| {
                if g.recv_demands.is_empty() {
                    g.turn_unsatisfied_recv = None;
                    g.turn_waker_count_at_recv_drop = None;
                }
                assigned = g.apply_next;
                g.apply_next += 1;
                g.apply_queue.push_back((assigned, command));
            });
            self.id = Some(assigned);
            return Poll::Pending;
        }
        let Some(id) = self.id else {
            return Poll::Pending;
        };
        let mut g = self
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = g.apply_results.iter().position(|(rid, _)| *rid == id) {
            let (_, result) = g.apply_results.swap_remove(pos);
            drop(g);
            self.finished = true;
            Poll::Ready(result)
        } else {
            Poll::Pending
        }
    }
}

impl Drop for ApplyBeam<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id.filter(|_| !self.finished) else {
            return;
        };
        let mut g = self
            .handle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = g.apply_results.iter().position(|(rid, _)| *rid == id) {
            let _ = g.apply_results.swap_remove(pos);
            return;
        }
        if let Some(pos) = g.apply_queue.iter().position(|(qid, _)| *qid == id) {
            g.apply_queue.remove(pos);
            return;
        }
        if g.apply_running == Some(id) {
            let abandoned = g.external.as_ref().is_some_and(|side| !side.closed);
            drop(g);
            if abandoned {
                self.handle.kill_now();
            }
        }
    }
}

/// Home 1 (`HomeTag::RustAsync`): standard Rust `Future` state machine executing directly
/// inside an `Actor` slot.
pub struct AsyncFutureHome {
    pub activation_id: u64,
    future: Pin<Box<dyn Future<Output = RawWord> + Send>>,
    waker_state: Arc<AsyncTaskWaker>,
    shared: Arc<Mutex<AsyncSharedMailbox>>,
    pub retired_sink: Arc<Mutex<Vec<RetiredRequest>>>,
    pub pinned_roots: Vec<RawWord>,
    /// `(deadline_ms, id)` of the body's sleeps that have not fired.
    sleeps: Vec<(u64, u64)>,
    /// Dedicated wheel timer token for this activation's sleeps (distinct from `ActorHot::active_timer`).
    pub sleep_timer: crate::TimerToken,
    /// Monotonic `TIMER_KIND_NATIVE_SLEEP` tag paired with `sleep_timer` (`0` when disarmed).
    pub sleep_seq: u32,
    /// The deadline `sleep_timer` is currently armed for.
    armed_deadline: Option<u64>,
    /// Optional completion slot when this `AsyncFutureHome` backs a same-pid callback or reentrant BIF.
    pub outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
}

impl AsyncFutureHome {
    pub fn new<F, Fut>(pid: RawWord, dir: Arc<crate::kernel::PidSlotDirectory>, factory: F) -> Self
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        Self::build(None, pid, dir, false, None, factory)
    }

    pub fn new_with_outcome<F, Fut>(
        pid: RawWord,
        dir: Arc<crate::kernel::PidSlotDirectory>,
        outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>>,
        factory: F,
    ) -> Self
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        Self::build(None, pid, dir, false, Some(outcome_slot), factory)
    }

    /// Constructs an [`AsyncFutureHome`] bound to a pre-allocated `activation_id`
    /// and completion `outcome_slot` (used by same-pid reentrant BIFs).
    pub fn new_with_id_and_outcome<F, Fut>(
        activation_id: u64,
        pid: RawWord,
        dir: Arc<crate::kernel::PidSlotDirectory>,
        outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>>,
        factory: F,
    ) -> Self
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        Self::build(
            Some(activation_id),
            pid,
            dir,
            false,
            Some(outcome_slot),
            factory,
        )
    }

    /// A home whose body is polled by a caller's executor through the returned
    /// handle. The scheduler-side future only waits for [`AsyncHandle::finish`];
    /// each scheduler turn still runs the body's commands and delivers its
    /// messages, then wakes the caller.
    pub fn external(
        pid: RawWord,
        dir: Arc<crate::kernel::PidSlotDirectory>,
    ) -> (Self, AsyncHandle) {
        let mut caller_handle = None;
        let home = Self::build(None, pid, dir, true, None, |handle| {
            let shared = Arc::clone(&handle.inner);
            caller_handle = Some(handle);
            core::future::poll_fn(move |_cx| {
                let finished = shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .external
                    .as_ref()
                    .is_some_and(|side| side.finished);
                if finished {
                    Poll::Ready(RawWord::atom(dreamvm_core_word::ATOM_OK))
                } else {
                    Poll::Pending
                }
            })
        });
        (
            home,
            caller_handle.expect("build passes the handle to its factory"),
        )
    }

    fn build<F, Fut>(
        explicit_activation_id: Option<u64>,
        pid: RawWord,
        dir: Arc<crate::kernel::PidSlotDirectory>,
        external: bool,
        outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
        factory: F,
    ) -> Self
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        let activation_id = explicit_activation_id.unwrap_or_else(alloc_activation_id);
        let waker_state = Arc::new(AsyncTaskWaker {
            dir,
            pid: AtomicU64::new(pid.0),
            activation_id,
        });
        let shared = Arc::new(Mutex::new(AsyncSharedMailbox {
            self_pid: pid,
            commands: VecDeque::new(),
            turn_custody: None,
            recv_next: 0,
            recv_demands: Vec::new(),
            external_ready_ids: Vec::new(),
            external_mailbox_empty: true,
            external_try_pop_filter: None,
            external_try_pop_done: false,
            external_try_pop_result: None,
            sleeps: SleepRequests::default(),
            apply_next: 0,
            apply_queue: VecDeque::new(),
            apply_running: None,
            apply_results: Vec::new(),
            pdict_next: 0,
            pdict_results: Vec::new(),
            pdict_cancelled: Vec::new(),
            turn_unsatisfied_recv: None,
            turn_waker_count_at_recv_drop: None,
            external: external.then(|| ExternalSide {
                waker: None,
                poke: Waker::from(Arc::clone(&waker_state)),
                try_pop_cvar: Arc::new(Condvar::new()),
                finished: false,
                closed: false,
            }),
        }));
        let retired_sink = Arc::new(Mutex::new(Vec::new()));
        let handle = AsyncHandle {
            inner: Arc::clone(&shared),
            retired_sink: Arc::clone(&retired_sink),
            waker_state: Arc::clone(&waker_state),
        };
        let fut = Box::pin(factory(handle));
        Self {
            activation_id,
            future: fut,
            waker_state,
            shared,
            retired_sink,
            pinned_roots: Vec::new(),
            sleeps: Vec::new(),
            sleep_timer: crate::TimerToken::NONE,
            sleep_seq: 0,
            armed_deadline: None,
            outcome_slot,
        }
    }

    /// Whether a caller's executor, not the scheduler, polls this home's body.
    pub fn is_external(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .external
            .is_some()
    }

    /// Wakes the caller polling an external body, after a scheduler turn
    /// delivered messages or completions to it.
    pub fn wake_external(&self) {
        let waker = self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .external
            .as_mut()
            .and_then(|side| side.waker.take());
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn set_pid(&mut self, pid: RawWord) {
        self.waker_state.pid.store(pid.0, Ordering::Release);
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .self_pid = pid;
    }

    pub fn deliver_apply_outcome(&mut self, res: ApplyOutcome) {
        let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(id) = g.apply_running.take() {
            g.apply_results.push((id, res));
        }
    }

    /// Whether another same-pid [`ApplyBeam`] request is queued behind the active one.
    pub fn has_pending_apply(&self) -> bool {
        let g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        g.apply_running.is_none() && !g.apply_queue.is_empty()
    }

    /// Completes the [`AsyncHandle::pdict`] / [`AsyncHandle::pdict_exact`] with
    /// sequence `seq` with the previous value, dropping it immediately if the
    /// awaiting future was already dropped.
    pub fn deliver_pdict_value(&mut self, seq: u64, previous: Option<DetachedTerm>) {
        let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = g.pdict_cancelled.iter().position(|&s| s == seq) {
            g.pdict_cancelled.swap_remove(pos);
            return;
        }
        g.pdict_results.push((seq, previous));
    }

    /// The activation's dedicated sleep wheel timer fired; the next turn fires due sleeps.
    pub fn notify_timer_fired(&mut self) {
        self.sleep_timer = crate::TimerToken::NONE;
        self.sleep_seq = 0;
        self.armed_deadline = None;
    }

    /// Cancels `sleep_timer` on `wheel` if armed (e.g. when the activation completes or drops).
    pub fn cancel_sleep_timer(&mut self, wheel: &mut crate::LocalTimerWheel) {
        if self.sleep_timer.is_some() {
            let _ = wheel.cancel(self.sleep_timer);
            self.sleep_timer = crate::TimerToken::NONE;
            self.sleep_seq = 0;
            self.armed_deadline = None;
        }
    }

    /// Times the sleeps the body armed, forgets those it dropped, and fires
    /// those due by `wheel`'s clock using this activation's own `sleep_timer`
    /// (`TIMER_KIND_NATIVE_SLEEP`, leaving `ActorHot::active_timer` untouched across
    /// nested `apply_beam` calls!). Returns whether a sleep fired.
    pub fn settle_sleeps(&mut self, wheel: &mut crate::LocalTimerWheel, pid: RawWord) -> bool {
        let now = u64::try_from(wheel.now().as_millis()).unwrap_or(u64::MAX);
        let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let requests = &mut g.sleeps;
        for (id, delay_ms) in requests.armed.drain(..) {
            self.sleeps.push((wheel.deadline_after(delay_ms), id));
        }
        let cancelled = core::mem::take(&mut requests.cancelled);
        let fired_before = requests.fired.len();
        self.sleeps.retain(|&(deadline, id)| {
            if cancelled.contains(&id) {
                false
            } else if deadline <= now {
                requests.fired.push(id);
                false
            } else {
                true
            }
        });
        let fired = requests.fired.len() > fired_before;
        drop(g);
        let earliest = self.sleeps.iter().map(|&(deadline, _)| deadline).min();
        if earliest != self.armed_deadline {
            if self.sleep_timer.is_some() {
                let _ = wheel.cancel(self.sleep_timer);
            }
            if let Some(deadline) = earliest {
                let seq = alloc_native_sleep_seq();
                self.sleep_timer =
                    wheel.schedule_tagged_at(deadline, pid.0, crate::TIMER_KIND_NATIVE_SLEEP, seq);
                self.sleep_seq = seq;
            } else {
                self.sleep_timer = crate::TimerToken::NONE;
                self.sleep_seq = 0;
            }
            self.armed_deadline = earliest;
        }
        fired
    }

    /// Returns the first currently armed `RecvFilter` on this activation, if any.
    pub fn active_recv_demand(&self) -> Option<RecvFilter> {
        let g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        g.recv_demands
            .first()
            .map(|&(_, f)| f)
            .or(g.turn_unsatisfied_recv)
    }

    /// Whether an external (`with_process`) caller has ready `RecvDemand`s to wake for.
    pub fn has_external_ready(&self) -> bool {
        !self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .external_ready_ids
            .is_empty()
    }

    /// Satisfies any external (`with_process`) `try_recv` pop request and marks ready `recv`
    /// demands without popping `Actor::mailbox` until `AsyncRecv::poll` commits!
    pub fn satisfy_external_recv_demands(
        &mut self,
        mailbox: &mut crate::MailboxQueue,
        msg_head: &mut u32,
        save_cursor: &mut u32,
        heap: &mut RegionOwner,
        popped_traces: &mut Vec<(RawWord, crate::MessageCausalToken)>,
    ) {
        let mut cvar_to_notify = None;
        {
            let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if g.external.is_none() {
                return;
            }
            if let Some(filter) = g.external_try_pop_filter.take() {
                let heap_ref = &*heap;
                if let Some((msg, ctok)) =
                    mailbox.pop_matching_with_causal(msg_head, save_cursor, |w| {
                        filter.matches(heap_ref, w)
                    })
                {
                    popped_traces.push((msg, ctok));
                    g.external_try_pop_result = Some(DetachedTerm::from_owner(heap, msg));
                }
                g.external_try_pop_done = true;
                cvar_to_notify = g.external.as_ref().map(|s| Arc::clone(&s.try_pop_cvar));
            }
            let heap_ref = &*heap;
            let mut ready = Vec::new();
            for &(id, filter) in &g.recv_demands {
                if !g.external_ready_ids.contains(&id)
                    && mailbox.has_matching(*msg_head, |w| filter.matches(heap_ref, w))
                {
                    ready.push(id);
                }
            }
            g.external_ready_ids.extend(ready);
            g.external_mailbox_empty = !mailbox.has_unread(*msg_head);
        }
        if let Some(cvar) = cvar_to_notify {
            cvar.notify_all();
        }
    }

    pub fn drain_commands(&mut self) -> Vec<AsyncDriverCommand> {
        let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let mut commands: Vec<_> = g
            .commands
            .drain(..)
            .filter(|c| match c {
                AsyncDriverCommand::StartCall { cell, .. } => cell.try_activate(),
                _ => true,
            })
            .collect();
        if g.apply_running.is_none()
            && let Some((id, cmd)) = g.apply_queue.pop_front()
        {
            g.apply_running = Some(id);
            commands.push(cmd);
        }
        commands
    }

    pub fn poll_future(&mut self) -> Poll<RawWord> {
        let waker = Waker::from(Arc::clone(&self.waker_state));
        let mut cx = Context::from_waker(&waker);
        self.future.as_mut().poll(&mut cx)
    }

    /// Polls `self.future` while lending turn-scoped custody of `(mailbox, heap, msg_head, save_cursor)`
    /// into `self.shared` via a panic-safe RAII guard, so `AsyncHandle::try_recv` and `AsyncRecv::poll`
    /// dequeue directly from `Actor::mailbox` ONLY on explicit demand.
    pub fn poll_future_with_mailbox(
        &mut self,
        mailbox: &mut crate::MailboxQueue,
        msg_head: &mut u32,
        save_cursor: &mut u32,
        heap: &mut RegionOwner,
        popped_traces: &mut Vec<(RawWord, crate::MessageCausalToken)>,
    ) -> Poll<RawWord> {
        struct CustodyGuard<'a> {
            shared: &'a Mutex<AsyncSharedMailbox>,
            mailbox: &'a mut crate::MailboxQueue,
            heap: &'a mut RegionOwner,
            msg_head: &'a mut u32,
            save_cursor: &'a mut u32,
            popped_traces: &'a mut Vec<(RawWord, crate::MessageCausalToken)>,
        }
        impl Drop for CustodyGuard<'_> {
            fn drop(&mut self) {
                let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(mut custody) = g.turn_custody.take() {
                    *self.mailbox = custody.mailbox;
                    *self.heap = custody.heap;
                    *self.msg_head = custody.msg_head;
                    *self.save_cursor = custody.save_cursor;
                    self.popped_traces.append(&mut custody.popped_traces);
                }
            }
        }

        {
            let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            g.turn_unsatisfied_recv = None;
            g.turn_waker_count_at_recv_drop = None;
            g.turn_custody = Some(TurnMailboxCustody {
                mailbox: core::mem::take(mailbox),
                heap: core::mem::replace(heap, RegionOwner::with_capacity(0, 0)),
                msg_head: *msg_head,
                save_cursor: *save_cursor,
                popped_traces: Vec::new(),
            });
        }
        let _guard = CustodyGuard {
            shared: &self.shared,
            mailbox,
            heap,
            msg_head,
            save_cursor,
            popped_traces,
        };
        let poll_res = {
            let waker = Waker::from(Arc::clone(&self.waker_state));
            let mut cx = Context::from_waker(&waker);
            self.future.as_mut().poll(&mut cx)
        };
        {
            let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(drop_waker_count) = g.turn_waker_count_at_recv_drop.take()
                && g.recv_demands.is_empty()
                && Arc::strong_count(&self.waker_state) >= drop_waker_count
            {
                g.turn_unsatisfied_recv = None;
            }
        }
        poll_res
    }
}

impl Drop for AsyncFutureHome {
    /// The actor is gone: an external body learns its process closed.
    fn drop(&mut self) {
        let (waker, cvar) = self
            .shared
            .lock()
            .ok()
            .map(|mut g| {
                if let Some(side) = g.external.as_mut() {
                    side.closed = true;
                    (side.waker.take(), Some(Arc::clone(&side.try_pop_cvar)))
                } else {
                    (None, None)
                }
            })
            .unwrap_or((None, None));
        if let Some(cvar) = cvar {
            cvar.notify_all();
        }
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

// ============================================================================
// 4. Home 2 — `ServiceHome<S: TypedGenServer>` (OTP `$gen_call` / `$gen_cast`)
// ============================================================================

/// Caller reply handle decoded from `{'$gen_call', {ClientPid, Tag}, Req}`.
///
/// The handle owns copies of `ClientPid` and `Tag`, so a service may keep it
/// past the turn that received the call (a deferred reply) and across heap
/// collections. Local pids and reference tags stay inline with no allocation.
#[derive(Clone, Debug)]
pub struct GenCallFrom {
    client: DetachedTerm,
    tag: DetachedTerm,
    tag_ref_id: Option<u64>,
}

impl GenCallFrom {
    /// Copies the `{ClientPid, Tag}` words read from a message in the current turn.
    pub fn detach(heap: &mut RegionOwner, client: RawWord, tag: RawWord) -> Self {
        let tag_ref_id = gen_call_tag_ref_id(heap, tag);
        Self {
            client: DetachedTerm::from_owner(heap, client),
            tag: DetachedTerm::from_owner(heap, tag),
            tag_ref_id,
        }
    }

    /// The caller's pid word when it is a local (immediate) pid.
    #[must_use]
    pub fn client_pid(&self) -> Option<RawWord> {
        match self.client {
            DetachedTerm::Immediate(w) if w.as_pid().is_some() => Some(w),
            _ => None,
        }
    }

    /// The reference id when `Tag` is a local reference.
    #[must_use]
    pub const fn tag_ref_id(&self) -> Option<u64> {
        self.tag_ref_id
    }

    /// Copies `{Tag, Reply}` off `heap`; `reply` is a word on `heap` from the
    /// current turn.
    pub fn reply_term(&self, heap: &mut RegionOwner, reply: RawWord) -> DetachedTerm {
        let tag_w = self.tag.materialize_into(heap);
        heap.reserve_young(3);
        let idx = heap.young_top;
        heap.young[idx] = RawWord::tuple_header(2);
        heap.young[idx + 1] = tag_w;
        heap.young[idx + 2] = reply;
        heap.young_top = idx + 3;
        DetachedTerm::from_owner(heap, RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx))
    }

    /// Where the reply goes: the caller's reply alias when `Tag` is an active
    /// alias reference, so an expired caller never receives it, else its pid.
    #[must_use]
    pub fn reply_route(&self) -> Option<GenReplyRoute> {
        match self.tag_ref_id {
            Some(ref_id) if (ref_id & crate::ALIAS_REF_FLAG) != 0 => {
                Some(GenReplyRoute::Alias(ref_id))
            }
            _ => self.client_pid().map(GenReplyRoute::Pid),
        }
    }

    /// Queues `{Tag, Reply}` on the turn's outbound lists by [`Self::reply_route`].
    pub fn push_reply(
        &self,
        heap: &mut RegionOwner,
        reply: RawWord,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) {
        let Some(route) = self.reply_route() else {
            return;
        };
        let det = self.reply_term(heap, reply);
        match route {
            GenReplyRoute::Alias(ref_id) => alias_outbound.push((ref_id, det)),
            GenReplyRoute::Pid(pid) => outbound.push((pid, det)),
        }
    }
}

/// The reference a `$gen_call` tag carries: the tag itself, or the `Ref` of
/// `[alias | Ref]` and `[[alias | Ref] | _]`, the shapes `gen:reply/2` answers
/// through the alias (`gen.erl`).
fn gen_call_tag_ref_id(heap: &RegionOwner, tag: RawWord) -> Option<u64> {
    if let Some(ref_id) = crate::kernel::read_local_ref_id(heap, tag) {
        return Some(ref_id);
    }
    let head_tail = |w: RawWord| {
        heap.with_turn_read(w, |read, bw| {
            read.as_cons(bw).map(|(h, t)| (h.raw(), t.raw()))
        })
        .flatten()
    };
    let (head, tail) = head_tail(tag)?;
    let (head, tail) = if head.tag() == TAG_CONS {
        head_tail(head)?
    } else {
        (head, tail)
    };
    // `alias` is the only head `gen` writes; an alias reference is enough to
    // route through it.
    head.as_atom()?;
    crate::kernel::read_local_ref_id(heap, tail).filter(|id| id & crate::ALIAS_REF_FLAG != 0)
}

/// Destination of a `$gen_call` reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenReplyRoute {
    /// The caller's reply alias reference id.
    Alias(u64),
    /// The caller's local pid.
    Pid(RawWord),
}

pub enum CallAction<R> {
    Reply(R),
    Defer,
    Stop { reason_atom: u32, reply: Option<R> },
}

pub enum CastAction {
    Continue,
    Stop { reason_atom: u32 },
}

pub struct ServiceCtx<'a> {
    pub self_pid: RawWord,
    pub heap: &'a mut RegionOwner,
    pub outbound: &'a mut Vec<(RawWord, DetachedTerm)>,
    pub alias_outbound: &'a mut Vec<(u64, DetachedTerm)>,
    pub pending_apply: &'a mut Option<(String, String, Vec<RawWord>, bool)>,
    pub last_apply_outcome: Option<BoundaryOutcome>,
}

impl<'a> ServiceCtx<'a> {
    /// Replies to a deferred or active OTP `$gen_call` (`{Tag, Reply}`) via alias or pid!
    pub fn reply<R: BeamEncode>(&mut self, from: &GenCallFrom, reply: &R) {
        let reply_w = reply.encode_to_owner(self.heap);
        from.push_reply(self.heap, reply_w, self.outbound, self.alias_outbound);
    }

    pub fn send<M: BeamEncode>(&mut self, target_pid: RawWord, msg: &M) {
        let w = msg.encode_to_owner(self.heap);
        let det = DetachedTerm::from_owner(self.heap, w);
        self.outbound.push((target_pid, det));
    }

    pub fn request_apply_beam(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: Vec<RawWord>,
        catch_exceptions: bool,
    ) {
        *self.pending_apply = Some((
            mod_name.to_owned(),
            fun_name.to_owned(),
            args,
            catch_exceptions,
        ));
    }
}

/// Strongly-typed Rust `GenServer` speaking OTP's native `$gen_call` / `$gen_cast` wire format.
pub trait TypedGenServer: Send + 'static {
    type CallReq: for<'a, 'turn> BeamDecode<'a, 'turn>;
    type CallReply: BeamEncode;
    type CastMsg: for<'a, 'turn> BeamDecode<'a, 'turn>;

    /// Handles a call. Clone `from` to keep it for a deferred reply.
    fn handle_call(
        &mut self,
        from: &GenCallFrom,
        req: Self::CallReq,
        ctx: &mut ServiceCtx<'_>,
    ) -> CallAction<Self::CallReply>;

    fn handle_cast(&mut self, msg: Self::CastMsg, ctx: &mut ServiceCtx<'_>) -> CastAction {
        let _ = (msg, ctx);
        CastAction::Continue
    }

    /// Handles any other message. `msg` is valid only during this call.
    fn handle_info(&mut self, msg: RawWord, ctx: &mut ServiceCtx<'_>) -> CastAction {
        let _ = (msg, ctx);
        CastAction::Continue
    }

    fn on_apply_complete(&mut self, outcome: BoundaryOutcome, ctx: &mut ServiceCtx<'_>) {
        let _ = (outcome, ctx);
    }

    fn inspect_crash_summary(&self, _sensitive: bool) -> Option<String> {
        None
    }
}

pub enum ServiceTurnStep {
    WaitForMessage,
    YieldMore,
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<RawWord>,
        catch_exceptions: bool,
    },
    /// Exit with `reason`; `normal` completes the process.
    Stop {
        reason: DetachedTerm,
    },
    /// Exit with `reason` as a `gen_server` that stopped does: unless `reason`
    /// is `normal`, `shutdown` or `{shutdown, _}`, log the `{gen_server,
    /// terminate}` report first (`gen_server:error_info/7`).
    StopReported {
        reason: DetachedTerm,
        report: Box<TerminateReport>,
    },
}

/// What a stopped `gen_server`'s `{gen_server, terminate}` report names.
pub struct TerminateReport {
    /// The registered name, or the pid.
    pub name: DetachedTerm,
    /// The request of the call being handled, or the whole cast or info
    /// message.
    pub last_message: DetachedTerm,
    /// The server's state as `sys:get_state/1` shows it.
    pub state: DetachedTerm,
    /// The calling process of the call being handled, or `undefined`.
    pub client: DetachedTerm,
}

impl ServiceTurnStep {
    /// Exit with the atom `reason_atom`.
    #[must_use]
    pub const fn stop_atom(reason_atom: u32) -> Self {
        Self::Stop {
            reason: DetachedTerm::immediate(RawWord::atom(reason_atom)),
        }
    }
}

/// Exit reason `{rust_panic, Message}` for a Rust panic contained at a home turn.
///
/// `Message` is the panic text as a binary, truncated on a character boundary
/// to [`dreamvm_resources::native_panic::MAX_PANIC_MSG_BYTES`]. Every process
/// home reports a contained panic with this one shape.
pub fn rust_panic_exit_reason(
    heap: &mut RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    payload: &(dyn core::any::Any + Send),
) -> DetachedTerm {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    let message = dreamvm_resources::native_panic::truncate_panic_message(message);
    // Reserve the binary and the tuple up front so neither spills to overflow.
    let bin_words = 2 + message.len().div_ceil(8);
    heap.reserve_young(bin_words + 3);
    let bin = heap
        .with_heap_mut(|h| alloc_binary_raw(h, message.as_bytes()))
        .map_or(RawWord::nil(), |(word, _)| word);
    let idx = heap.young_top;
    heap.young[idx] = RawWord::tuple_header(2);
    heap.young[idx + 1] = RawWord::atom(atoms.intern("rust_panic"));
    heap.young[idx + 2] = bin;
    heap.young_top = idx + 3;
    DetachedTerm::from_owner(heap, RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx))
}

/// Turn interface of a Rust service home.
///
/// Heap words a step receives (`msg`, an apply outcome) or writes on `heap`
/// are valid only until the step returns: between steps the runtime may
/// collect the heap, rooted only by the unread mailbox and the process
/// dictionary. Keep owned values such as [`DetachedTerm`] or [`GenCallFrom`]
/// across steps, never raw heap words. The argument words of a returned
/// [`ServiceTurnStep::ApplyBeam`] stay valid until the runtime starts the apply.
pub trait ServiceHomeObj: Send {
    /// Whether this service has non-mailbox continuation work queued (e.g. `handle_continue`).
    fn has_pending_work(&self) -> bool {
        false
    }

    /// Optional pre-mailbox continuation step (e.g. `handle_continue`) executed before
    /// inspecting `Actor::mailbox`.
    fn step_pending(
        &mut self,
        _self_pid: RawWord,
        _heap: &mut RegionOwner,
        _outbound: &mut Vec<(RawWord, DetachedTerm)>,
        _alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> Option<ServiceTurnStep> {
        None
    }

    /// Selective `RecvDemand` predicate consulted before popping `msg` from `Actor::mailbox`
    /// (used while `sys:suspend` is active so non-`sys` messages stay in `Actor::mailbox`).
    fn accepts_message(&self, _heap: &RegionOwner, _msg: RawWord) -> bool {
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn step_message(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep;

    /// Resumes after a same-pid BEAM apply requested by [`ServiceTurnStep::ApplyBeam`].
    ///
    /// The returned step runs before the next mailbox message: another apply,
    /// a stop, or [`ServiceTurnStep::YieldMore`] to return to the mailbox.
    fn resume_after_apply(
        &mut self,
        _self_pid: RawWord,
        _outcome: BoundaryOutcome,
        _heap: &mut RegionOwner,
        _outbound: &mut Vec<(RawWord, DetachedTerm)>,
        _alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        ServiceTurnStep::YieldMore
    }

    /// Local monitors the last step removed while they were active. The
    /// scheduler marks each flushed, so a `DOWN` still in flight for it is
    /// dropped, as OTP drops one whose monitor has left the observer's table.
    fn take_flushed_monitors(&mut self) -> Vec<u64> {
        Vec::new()
    }

    /// The sends of the last step to a registered name: each one's index in
    /// that step's `outbound`, with the name, which its `send` trace event
    /// names.
    fn take_send_names(&mut self) -> Vec<(usize, u32)> {
        Vec::new()
    }

    /// Whether linked exit signals arrive as `{'EXIT', From, Reason}` messages.
    fn trap_exit(&self) -> bool {
        false
    }

    /// Updates the cached `process_flag(sensitive, bool)` state observed by diagnostic
    /// `get_state` / `inspect_state` queries before `step_message` runs.
    fn set_sensitive_hint(&mut self, _sensitive: bool) {}

    /// Renders a post-unwind or crashdump diagnostic state string when supported (`#[derive(Inspect)]`).
    fn inspect_crash_summary(&self, _sensitive: bool) -> Option<String> {
        None
    }
}

fn is_tuple_of_arity(read: &TurnRead<'_, '_>, word: RawWord, expected: usize) -> bool {
    if word.tag() != TAG_TUPLE {
        return false;
    }
    let s = read.space_slice(word.0);
    let Some(hdr) = s.get(word.ptr_index()).map(|w| w.0) else {
        return false;
    };
    (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE && RawWord::header_payload(hdr) == expected
}

fn is_pid_word(read: &TurnRead<'_, '_>, word: RawWord) -> bool {
    if word.as_pid().is_some() {
        return true;
    }
    if word.tag() != TAG_BOXED {
        return false;
    }
    let s = read.space_slice(word.0);
    let Some(hdr) = s
        .get(word.ptr_index())
        .map(|w| dreamvm_core_word::HeaderWord(w.0))
    else {
        return false;
    };
    hdr.subtag_raw() == dreamvm_core_word::HDR_EXTERNAL_ID
        && hdr.flags() == dreamvm_core_word::erly_bridge::EXT_ID_KIND_PID
}

pub struct ServiceHome<S: TypedGenServer> {
    pub state: S,
}

impl<S: TypedGenServer> ServiceHome<S> {
    pub fn boxed(state: S) -> Box<dyn ServiceHomeObj> {
        Box::new(Self { state })
    }
}

impl<S: TypedGenServer> ServiceHomeObj for ServiceHome<S> {
    fn step_message(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        // Inspect envelope header (`{'$gen_call', {ClientPid, Tag}, Req}` or `{'$gen_cast', Msg}`).
        enum ParsedEnvelope<Req, Cast> {
            Call(RawWord, RawWord, Req),
            Cast(Cast),
            Info,
        }
        let parsed: ParsedEnvelope<S::CallReq, S::CastMsg> = heap
            .with_turn_read(msg, |read, bw| {
                if msg.tag() != TAG_TUPLE {
                    return ParsedEnvelope::Info;
                }
                let s = read.space_slice(msg.0);
                let idx = msg.ptr_index();
                let Some(hdr) = s.get(idx).map(|w| w.0) else {
                    return ParsedEnvelope::Info;
                };
                if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                    return ParsedEnvelope::Info;
                }
                let arity = RawWord::header_payload(hdr);
                let tag_atom = s.get(idx + 1).and_then(|w| w.as_atom());
                if arity == 3
                    && tag_atom == Some(atom_gen_call)
                    && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                    && is_tuple_of_arity(read, from_bw.raw(), 2)
                    && let Some(client_bw) = read.tuple_element_1based(from_bw, 1)
                    && is_pid_word(read, client_bw.raw())
                    && let Some(tag_bw) = read.tuple_element_1based(from_bw, 2)
                    && let Some(req_bw) = read.tuple_element_1based(bw, 3)
                    && let Some(decoded_req) = S::CallReq::decode_from_turn(read, req_bw)
                {
                    return ParsedEnvelope::Call(client_bw.raw(), tag_bw.raw(), decoded_req);
                }
                if arity == 2
                    && tag_atom == Some(atom_gen_cast)
                    && let Some(cast_bw) = read.tuple_element_1based(bw, 2)
                    && let Some(decoded_cast) = S::CastMsg::decode_from_turn(read, cast_bw)
                {
                    return ParsedEnvelope::Cast(decoded_cast);
                }
                ParsedEnvelope::Info
            })
            .unwrap_or(ParsedEnvelope::Info);

        let mut pending_apply = None;
        let mut ctx = ServiceCtx {
            self_pid,
            heap,
            outbound,
            alias_outbound,
            pending_apply: &mut pending_apply,
            last_apply_outcome: None,
        };

        let stop_reason = match parsed {
            ParsedEnvelope::Call(client, tag, req) => {
                let from = GenCallFrom::detach(ctx.heap, client, tag);
                match self.state.handle_call(&from, req, &mut ctx) {
                    CallAction::Reply(rep) => {
                        ctx.reply(&from, &rep);
                        None
                    }
                    CallAction::Defer => None,
                    CallAction::Stop { reason_atom, reply } => {
                        if let Some(rep) = reply {
                            ctx.reply(&from, &rep);
                        }
                        Some(reason_atom)
                    }
                }
            }
            ParsedEnvelope::Cast(cmsg) => match self.state.handle_cast(cmsg, &mut ctx) {
                CastAction::Continue => None,
                CastAction::Stop { reason_atom } => Some(reason_atom),
            },
            ParsedEnvelope::Info => match self.state.handle_info(msg, &mut ctx) {
                CastAction::Continue => None,
                CastAction::Stop { reason_atom } => Some(reason_atom),
            },
        };

        if let Some(reason_atom) = stop_reason {
            ServiceTurnStep::stop_atom(reason_atom)
        } else if let Some((mod_name, fun_name, args, catch_exceptions)) = pending_apply {
            ServiceTurnStep::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions,
            }
        } else {
            ServiceTurnStep::YieldMore
        }
    }

    fn resume_after_apply(
        &mut self,
        self_pid: RawWord,
        outcome: BoundaryOutcome,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let mut pending_apply = None;
        let mut ctx = ServiceCtx {
            self_pid,
            heap,
            outbound,
            alias_outbound,
            pending_apply: &mut pending_apply,
            last_apply_outcome: Some(outcome.clone()),
        };
        self.state.on_apply_complete(outcome, &mut ctx);
        match pending_apply {
            Some((mod_name, fun_name, args, catch_exceptions)) => ServiceTurnStep::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions,
            },
            None => ServiceTurnStep::YieldMore,
        }
    }

    fn inspect_crash_summary(&self, sensitive: bool) -> Option<String> {
        self.state.inspect_crash_summary(sensitive)
    }
}

// ============================================================================
// 5. Home 3 — `FiberHome` (Scheduler-Pinned Yielding Coroutine + GC Roots)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MigrationError {
    ActorNotFound,
    /// `FiberHome` coroutines are pinned to their home scheduler (`system_limit`).
    PinnedFiberSystemLimit,
}

pub enum FiberStep {
    Yield,
    /// Active `RecvDemand` armed on `Actor::mailbox`.
    WaitRecv,
    /// Parked waiting on a non-mailbox event (`CallWait` or external wake).
    WaitNative,
    /// Parks the fiber on the shard's `LocalTimerWheel` (`TIMER_KIND_NATIVE_SLEEP`) for
    /// `delay_ms` milliseconds (`0` yields once without arming a timer).
    WaitSleep {
        delay_ms: u64,
    },
    /// Starts a shard-managed OTP `$gen_call` (`CallWaitEntry`) on this fiber's `activation_id`.
    StartCall {
        target: RawWord,
        req_payload: DetachedTerm,
        deadline: CallDeadline,
    },
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<RawWord>,
        catch_exceptions: bool,
    },
    Done(RawWord),
}

pub struct FiberCtx<'a> {
    pub self_pid: RawWord,
    pub activation_id: u64,
    pub heap: &'a mut RegionOwner,
    pub mailbox: &'a mut crate::MailboxQueue,
    pub msg_head: &'a mut u32,
    pub save_cursor: &'a mut u32,
    pub popped_traces: &'a mut Vec<(RawWord, crate::MessageCausalToken)>,
    pub apply_outcome: Option<BoundaryOutcome>,
    pub call_outcome: Option<CallWaitOutcome>,
    /// The fiber's monitors whose `DOWN` the process accepted since the last resume.
    pub accepted_down_refs: Vec<u64>,
    pub outbound: &'a mut Vec<(RawWord, DetachedTerm)>,
    /// Present while the process is traced with `send`: a fiber that delivers
    /// a message itself, rather than through `outbound`, records a copy here.
    pub traced_sends: Option<&'a mut Vec<(SentTo, DetachedTerm)>>,
    pub cold: &'a mut Option<Box<crate::ColdSuspendedState, crate::OriginAlloc<crate::Processes>>>,
}

/// Where a Rust home sent a message, as its `send` trace event names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SentTo {
    /// A pid.
    Process(RawWord),
    /// A registered name (an atom id) and the process it named when sent.
    Name { name: u32, pid: RawWord },
    /// A process alias.
    Alias(u64),
}

impl SentTo {
    /// The process the message goes to, or `None` for an alias.
    #[must_use]
    pub const fn process(self) -> Option<RawWord> {
        match self {
            Self::Process(pid) | Self::Name { pid, .. } => Some(pid),
            Self::Alias(_) => None,
        }
    }

    /// What a `send` trace event names as the destination: the registered
    /// name for a send to one, as OTP's names it.
    #[must_use]
    pub const fn traced_as(self) -> Option<RawWord> {
        match self {
            Self::Process(pid) => Some(pid),
            Self::Name { name, .. } => Some(RawWord::atom(name)),
            Self::Alias(_) => None,
        }
    }
}

impl<'a> FiberCtx<'a> {
    /// Pops the oldest unread message directly from `Actor::mailbox` on explicit demand.
    #[inline]
    pub fn try_pop_message(&mut self) -> Option<RawWord> {
        let (msg, ctok) = self
            .mailbox
            .pop_front_with_causal(self.msg_head, self.save_cursor)?;
        self.popped_traces.push((msg, ctok));
        Some(msg)
    }

    pub fn send(&mut self, target_pid: RawWord, word: RawWord) {
        let det = DetachedTerm::from_owner(self.heap, word);
        self.outbound.push((target_pid, det));
    }

    /// Drops the `DOWN` of monitor `mon_ref`, which the fiber removed while it
    /// was active, should that `DOWN` still be in flight: OTP turns a `DOWN`
    /// signal into a message only while its monitor is in the observer's table.
    pub fn flush_monitor(&mut self, mon_ref: u64) {
        crate::flush_monitors(self.cold, [mon_ref]);
    }

    /// Records monitor `mon_ref` on `target` (`NIL` when remote) as the process's, made
    /// by this fiber activation.
    pub fn record_monitor(&mut self, mon_ref: u64, target: RawWord) {
        let cold = self
            .cold
            .get_or_insert_with(crate::ColdSuspendedState::new_empty);
        cold.outbound_monitors
            .push(crate::OriginMonitor::by_id(mon_ref, target));
        cold.fiber_monitor_owners
            .push((mon_ref, self.activation_id));
    }

    /// Removes monitor `mon_ref` and its owner from the process, returning the monitor
    /// if the process still held it.
    pub fn remove_monitor(&mut self, mon_ref: u64) -> Option<crate::OriginMonitor> {
        let cold = self.cold.as_mut()?;
        cold.fiber_monitor_owners.retain(|&(id, _)| id != mon_ref);
        let pos = cold
            .outbound_monitors
            .iter()
            .position(|m| m.monitor_ref == mon_ref)?;
        Some(cold.outbound_monitors.swap_remove(pos))
    }
}

/// Scheduler-pinned (`pinned = true`) yielding coroutine whose live `RawWord` roots are
/// traced and rewritten across Minor GC cycles via `pinned_roots_mut`.
pub trait FiberCoroutine: Send + 'static {
    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep;

    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        &mut []
    }
}

/// Execution wrapper for [`FiberCoroutine`] carrying its `activation_id`, GC-rooted
/// `pending_resume`, and shard-delivered `$gen_call` outcome.
pub struct FiberHome {
    pub activation_id: u64,
    pub coro: Box<dyn FiberCoroutine>,
    pub pending_resume: Option<BoundaryOutcome>,
    pub call_outcome: Option<CallWaitOutcome>,
    /// This fiber's monitors whose `DOWN` the process accepted, which the next resume
    /// takes as [`FiberCtx::accepted_down_refs`].
    pub accepted_down_refs: Vec<u64>,
    pub outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
    /// Dedicated wheel timer token for `FiberStep::WaitSleep`.
    pub sleep_timer: crate::TimerToken,
    /// Monotonic `TIMER_KIND_NATIVE_SLEEP` tag paired with `sleep_timer` (`0` when disarmed).
    pub sleep_seq: u32,
    /// `true` while parked on `FiberStep::WaitSleep` awaiting timer expiration.
    pub waiting_sleep: bool,
    /// `true` once the armed `sleep_timer` fired and the fiber may resume.
    pub sleep_fired: bool,
}

impl FiberHome {
    pub fn new(coro: Box<dyn FiberCoroutine>) -> Self {
        Self {
            activation_id: alloc_activation_id(),
            coro,
            pending_resume: None,
            call_outcome: None,
            accepted_down_refs: Vec::new(),
            outcome_slot: None,
            sleep_timer: crate::TimerToken::NONE,
            sleep_seq: 0,
            waiting_sleep: false,
            sleep_fired: false,
        }
    }

    pub fn new_with_id(
        activation_id: u64,
        coro: Box<dyn FiberCoroutine>,
        outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
    ) -> Self {
        Self {
            activation_id,
            coro,
            pending_resume: None,
            call_outcome: None,
            accepted_down_refs: Vec::new(),
            outcome_slot,
            sleep_timer: crate::TimerToken::NONE,
            sleep_seq: 0,
            waiting_sleep: false,
            sleep_fired: false,
        }
    }

    /// Cancels `sleep_timer` on `wheel` if armed and clears sleep wait state.
    pub fn cancel_sleep_timer(&mut self, wheel: &mut crate::LocalTimerWheel) {
        if self.sleep_timer.is_some() {
            let _ = wheel.cancel(self.sleep_timer);
            self.sleep_timer = crate::TimerToken::NONE;
        }
        self.sleep_seq = 0;
        self.waiting_sleep = false;
        self.sleep_fired = false;
    }
}

// ============================================================================
// 6. Home 4 — `ThreadHome` (`ThreadTierPool` Ceiling + `SPACE_DETACHED` Bridge)
// ============================================================================

/// Bounded OS-thread ceiling pool for `ThreadHome` actors.
///
/// Floors `max_threads == 0` to `1`. Permits are released idempotently via
/// [`ThreadPermit::release_on_drain_idle`] or RAII `Drop` (host wrappers keep
/// the permit live until terminal cleanup completes).
pub struct ThreadTierPool {
    max_threads: usize,
    active: AtomicUsize,
    mtx: Mutex<usize>,
    cvar: Condvar,
}

impl ThreadTierPool {
    /// Creates a bounded pool with at least `1` permit (`max_threads.max(1)`).
    pub fn new(max_threads: usize) -> Arc<Self> {
        Arc::new(Self {
            max_threads: max_threads.max(1),
            active: AtomicUsize::new(0),
            mtx: Mutex::new(0),
            cvar: Condvar::new(),
        })
    }

    pub fn active_permits(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<ThreadPermit> {
        let mut g = self.mtx.lock().unwrap_or_else(PoisonError::into_inner);
        if *g >= self.max_threads {
            return None;
        }
        *g += 1;
        self.active.store(*g, Ordering::Release);
        Some(ThreadPermit {
            pool: Arc::clone(self),
            released: false,
        })
    }

    /// Acquires a permit, waiting up to `timeout`.
    pub fn acquire_timeout(self: &Arc<Self>, timeout: Duration) -> Option<ThreadPermit> {
        let deadline = crate::instant_after(timeout);
        let mut g = self.mtx.lock().unwrap_or_else(PoisonError::into_inner);
        while *g >= self.max_threads {
            let rem = time_until(deadline);
            if rem.is_zero() {
                return None;
            }
            g = self
                .cvar
                .wait_timeout(g, rem)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *g += 1;
        self.active.store(*g, Ordering::Release);
        Some(ThreadPermit {
            pool: Arc::clone(self),
            released: false,
        })
    }

    fn release_after_drain(&self) {
        let mut g = self.mtx.lock().unwrap_or_else(PoisonError::into_inner);
        *g = g.saturating_sub(1);
        self.active.store(*g, Ordering::Release);
        self.cvar.notify_one();
    }
}

pub struct ThreadPermit {
    pool: Arc<ThreadTierPool>,
    released: bool,
}

impl ThreadPermit {
    /// Explicit `DrainThreadIdle` release step invoked after the thread finishes draining its
    /// final outbound effects.
    pub fn release_on_drain_idle(&mut self) {
        if !self.released {
            self.released = true;
            self.pool.release_after_drain();
        }
    }
}

impl Drop for ThreadPermit {
    fn drop(&mut self) {
        self.release_on_drain_idle();
    }
}

pub enum ThreadOutboundEffect {
    /// A message to `to`: a pid, or the process a registered name named.
    Send {
        to: SentTo,
        payload: DetachedTerm,
    },
    /// A message to a process alias, such as a `gen_server` call's reply.
    AliasSend {
        alias_ref: u64,
        payload: DetachedTerm,
    },
    Effect(ProcessEffect),
    /// Starts a shard-managed OTP `$gen_call` (`CallWaitEntry`) for this thread activation.
    StartCall {
        target: RawWord,
        req_payload: DetachedTerm,
        deadline: CallDeadline,
    },
    /// Reads, or with `value` replaces, `key` in the actor's process dictionary without `apply`.
    Pdict {
        key: RawWord,
        value: Option<DetachedTerm>,
    },
    /// Reads, or with `value` replaces, any compound [`DetachedTerm`] `key` in the
    /// actor's process dictionary using BEAM exact equality (`=:=`).
    PdictExact {
        key: DetachedTerm,
        value: Option<DetachedTerm>,
    },
    /// Run `M:F(Args)` as this process; the thread waits for the outcome.
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
    },
    FinishedOk(DetachedTerm),
    FinishedExit(DetachedTerm),
    FinishedOutcome(AsyncFunOutcome),
}

/// A same-pid apply's result: the return value, or a caught `(Class, Reason, Stacktrace)`.
pub type ApplyOutcome = Result<DetachedTerm, CaughtBeamException>;

/// Extracts the local monitor reference ID if `msg` is a 5-tuple
/// `{'DOWN', LocalRef(mon_ref), _, _, _}`.
fn extract_down_monitor_ref(msg: &DetachedTerm) -> Option<u64> {
    let DetachedTerm::Slab(slab) = msg else {
        return None;
    };
    let root = slab.root;
    if root.tag() != TAG_TUPLE || root.ptr_space() != dreamvm_core_word::SPACE_DETACHED {
        return None;
    }
    let idx = root.ptr_index();
    let hdr = slab.words.get(idx)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 5 {
        return None;
    }
    if slab.words.get(idx + 1)?.as_atom() != Some(dreamvm_core_word::ATOM_DOWN) {
        return None;
    }
    let ref_w = *slab.words.get(idx + 2)?;
    if ref_w.tag() != TAG_BOXED || ref_w.ptr_space() != dreamvm_core_word::SPACE_DETACHED {
        return None;
    }
    let ri = ref_w.ptr_index();
    let hdr = slab.words.get(ri)?.0;
    let w1 = slab.words.get(ri + 1)?.0;
    dreamvm_core_word::decode_vm_local_ref_id(hdr, w1)
}

/// Demand-driven inbox state between the scheduler shard and a dedicated `ThreadHome` worker.
#[derive(Default)]
struct ThreadInbox {
    messages: VecDeque<DetachedTerm>,
    recv_demand: bool,
    try_pop_pending: bool,
    try_pop_done: bool,
    probe_pending: bool,
    probe_reply: Option<usize>,
    pdict_done: bool,
    pdict_reply: Option<DetachedTerm>,
    call_outcome: Option<CallWaitOutcome>,
    apply_outcome: Option<ApplyOutcome>,
    retired_monitors: HashSet<u64>,
}

pub struct ThreadBridge {
    pub activation_id: u64,
    to_thread: Mutex<ThreadInbox>,
    to_thread_cvar: Condvar,
    from_thread: Mutex<VecDeque<ThreadOutboundEffect>>,
    actor_killed: AtomicBool,
    scheduler_attached: AtomicBool,
    pub drain_idle_completed: AtomicBool,
}

impl Default for ThreadBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl ThreadBridge {
    pub fn new() -> Self {
        Self::new_with_id(alloc_activation_id())
    }

    pub fn new_with_id(activation_id: u64) -> Self {
        Self {
            activation_id,
            to_thread: Mutex::new(ThreadInbox::default()),
            to_thread_cvar: Condvar::new(),
            from_thread: Mutex::new(VecDeque::new()),
            actor_killed: AtomicBool::new(false),
            scheduler_attached: AtomicBool::new(false),
            drain_idle_completed: AtomicBool::new(false),
        }
    }

    /// Marks this bridge as driven by a live scheduler shard (`Actor` installed).
    pub fn attach_scheduler(&self) {
        self.scheduler_attached.store(true, Ordering::Release);
    }

    /// Returns whether the thread currently has an active `RecvDemand` on `Actor::mailbox`.
    pub fn has_recv_demand(&self) -> bool {
        self.to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv_demand
    }

    /// Satisfies any pending `probe_mailbox_len`, `try_recv`, or blocking `recv_demand`
    /// directly from `Actor::mailbox` under `to_thread` mutex, leaving all unclaimed
    /// messages in `Actor::mailbox`. Returns `true` if `recv_demand` remains armed.
    pub fn satisfy_mailbox_demands(
        &self,
        mailbox: &mut crate::MailboxQueue,
        msg_head: &mut u32,
        save_cursor: &mut u32,
        heap: &mut RegionOwner,
        popped_traces: &mut Vec<(RawWord, crate::MessageCausalToken)>,
    ) -> bool {
        let mut g = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut notify = false;

        if g.probe_pending {
            let mut count = mailbox.unread_len(*msg_head);
            for m in &g.messages {
                if !g.retired_monitors.is_empty()
                    && let Some(mon_ref) = extract_down_monitor_ref(m)
                    && g.retired_monitors.contains(&mon_ref)
                {
                    continue;
                }
                count = count.saturating_add(1);
            }
            g.probe_pending = false;
            g.probe_reply = Some(count);
            notify = true;
        }

        let pop_one_filtered = |g: &mut ThreadInbox,
                                mailbox: &mut crate::MailboxQueue,
                                msg_head: &mut u32,
                                save_cursor: &mut u32,
                                heap: &mut RegionOwner,
                                popped_traces: &mut Vec<(RawWord, crate::MessageCausalToken)>|
         -> Option<DetachedTerm> {
            while let Some((msg, ctok)) = mailbox.pop_front_with_causal(msg_head, save_cursor) {
                let det = DetachedTerm::from_owner(heap, msg);
                if !g.retired_monitors.is_empty()
                    && let Some(mon_ref) = extract_down_monitor_ref(&det)
                    && g.retired_monitors.remove(&mon_ref)
                {
                    continue;
                }
                popped_traces.push((msg, ctok));
                return Some(det);
            }
            None
        };

        if g.try_pop_pending {
            if g.messages.is_empty()
                && let Some(det) =
                    pop_one_filtered(&mut g, mailbox, msg_head, save_cursor, heap, popped_traces)
            {
                g.messages.push_back(det);
            }
            g.try_pop_pending = false;
            g.try_pop_done = true;
            notify = true;
        }

        if g.recv_demand && g.messages.is_empty() {
            if let Some(det) =
                pop_one_filtered(&mut g, mailbox, msg_head, save_cursor, heap, popped_traces)
            {
                g.messages.push_back(det);
                g.recv_demand = false;
                notify = true;
            }
        } else if g.recv_demand && !g.messages.is_empty() {
            g.recv_demand = false;
            notify = true;
        }

        let still_demanding = g.recv_demand;
        drop(g);
        if notify {
            self.to_thread_cvar.notify_all();
        }
        still_demanding
    }

    pub fn push_to_thread(&self, msg: DetachedTerm) {
        let mut g = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !g.retired_monitors.is_empty()
            && let Some(mon_ref) = extract_down_monitor_ref(&msg)
            && g.retired_monitors.remove(&mon_ref)
        {
            return;
        }
        g.messages.push_back(msg);
        g.recv_demand = false;
        self.to_thread_cvar.notify_one();
    }

    /// Marks `mon_ref` as retired before submitting `ProcessEffect::Demonitor`,
    /// so any racing `'DOWN'` for `mon_ref` is dropped at the bridge or on
    /// receive rather than reaching the thread or a same-PID BEAM apply.
    pub fn retire_monitor(&self, mon_ref: u64) {
        self.to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retired_monitors
            .insert(mon_ref);
    }

    /// Reclaims `mon_ref` once the scheduler processes `ProcessEffect::Demonitor`.
    ///
    /// When `removed_active` is `true`, the monitor was still active and removed
    /// before firing so no `'DOWN'` ever entered `to_thread`. When `false`, any
    /// racing `'DOWN'` that already reached `to_thread` is removed before
    /// discarding the retired record.
    pub fn finish_demonitor(&self, mon_ref: u64, removed_active: bool) {
        let mut g = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !g.retired_monitors.remove(&mon_ref) {
            return;
        }
        if !removed_active
            && let Some(pos) = g
                .messages
                .iter()
                .position(|m| extract_down_monitor_ref(m) == Some(mon_ref))
        {
            g.messages.remove(pos);
        }
    }

    /// Number of retired private monitor references still awaiting reclamation.
    #[must_use]
    pub fn retired_monitor_count(&self) -> usize {
        self.to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retired_monitors
            .len()
    }

    /// Completes the thread's pending [`ThreadCtx::call_gen_server`].
    pub fn push_call_outcome(&self, outcome: CallWaitOutcome) {
        self.to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .call_outcome = Some(outcome);
        self.to_thread_cvar.notify_all();
    }

    /// Completes the thread's pending [`ThreadCtx::pdict`].
    pub fn push_pdict_reply(&self, previous: Option<DetachedTerm>) {
        let mut g = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        g.pdict_reply = previous;
        g.pdict_done = true;
        drop(g);
        self.to_thread_cvar.notify_all();
    }

    /// Completes the thread's pending [`ThreadCtx::apply_beam`].
    pub fn push_apply_outcome(&self, outcome: ApplyOutcome) {
        self.to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply_outcome = Some(outcome);
        self.to_thread_cvar.notify_all();
    }

    fn try_push_from_thread(&self, eff: ThreadOutboundEffect) -> bool {
        if self.actor_killed.load(Ordering::Acquire) {
            drop(eff);
            return false;
        }
        let mut out = self
            .from_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.actor_killed.load(Ordering::Acquire) {
            drop(out);
            drop(eff);
            return false;
        }
        out.push_back(eff);
        true
    }

    /// Queues an outbound effect from the worker thread unless this bridge has already
    /// been closed (`actor_killed`), in which case `eff` is immediately refused and dropped.
    pub fn push_from_thread(&self, eff: ThreadOutboundEffect) {
        let _ = self.try_push_from_thread(eff);
    }

    /// Returns `true` if the actor has terminated or the VM shut down this bridge.
    #[inline]
    #[must_use]
    pub fn is_actor_terminated(&self) -> bool {
        self.actor_killed.load(Ordering::Acquire)
    }

    /// Publishes the actor's end to a thread waiting on this bridge, fences any later
    /// `push_from_thread` calls, and drains and drops queued unread outbound effects.
    ///
    /// The flag is written under the inbox mutex, whose predicates the waiters check
    /// before entering their condition-variable wait, so a waiter that checked
    /// the old predicate cannot miss the notification between its check and
    /// its wait. Draining `from_thread` afterwards under its own lock ensures no
    /// concurrent `push_from_thread` can remain queued after this returns.
    pub fn notify_actor_terminated(&self) {
        let inbox = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.actor_killed.store(true, Ordering::Release);
        drop(inbox);
        self.to_thread_cvar.notify_all();
        let drained = {
            let mut out = self
                .from_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            core::mem::take(&mut *out)
        };
        drop(drained);
    }

    pub fn drain_from_thread(&self) -> Vec<ThreadOutboundEffect> {
        self.from_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }
}

/// Dedicated OS-thread execution context (`ThreadHome`) retaining the exact same `Pid`,
/// mailbox, links, and monitors as a standard BEAM process via `SPACE_DETACHED` slabs!
pub struct ThreadCtx {
    pid: RawWord,
    pub local_heap: RegionOwner,
    bridge: Arc<ThreadBridge>,
    wake_sched: Arc<dyn Fn() + Send + Sync>,
}

impl ThreadCtx {
    pub fn new(
        pid: RawWord,
        bridge: Arc<ThreadBridge>,
        wake_sched: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            pid,
            local_heap: RegionOwner::with_capacity(128, 128),
            bridge,
            wake_sched,
        }
    }

    #[inline(always)]
    pub fn self_pid(&self) -> RawWord {
        self.pid
    }

    #[inline(always)]
    pub fn activation_id(&self) -> u64 {
        self.bridge.activation_id
    }

    #[inline(always)]
    pub fn is_cancelled(&self) -> bool {
        self.bridge.is_actor_terminated()
    }

    pub fn send(&self, to: SentTo, payload: DetachedTerm) {
        if self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::Send { to, payload })
        {
            (self.wake_sched)();
        }
    }

    pub fn alias_send(&self, alias_ref: u64, payload: DetachedTerm) {
        if self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::AliasSend { alias_ref, payload })
        {
            (self.wake_sched)();
        }
    }

    pub fn send_encoded<T: BeamEncode>(&mut self, target: RawWord, val: &T) {
        let mark = self.local_heap.young_mark();
        let word = val.encode_to_owner(&mut self.local_heap);
        let det = DetachedTerm::from_owner(&mut self.local_heap, word);
        self.local_heap.rewind_young(mark);
        self.send(SentTo::Process(target), det);
    }

    pub fn effect(&self, effect: ProcessEffect) {
        if self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::Effect(effect))
        {
            (self.wake_sched)();
        }
    }

    pub fn link(&self, target: RawWord) {
        self.effect(ProcessEffect::Link { target });
    }

    pub fn monitor(&self, target: RawWord) -> u64 {
        let monitor_ref = alloc_kernel_ref_id();
        self.effect(ProcessEffect::Monitor {
            target,
            monitor_ref,
        });
        monitor_ref
    }

    /// Retires a private call monitor at the bridge and submits its
    /// `ProcessEffect::Demonitor` to the scheduler.
    pub fn retire_monitor(&self, target: RawWord, monitor_ref: u64) {
        self.bridge.retire_monitor(monitor_ref);
        self.effect(ProcessEffect::Demonitor {
            target,
            monitor_ref,
        });
    }

    /// Number of retired private monitor references awaiting bridge reclamation.
    #[must_use]
    pub fn retired_monitor_count(&self) -> usize {
        self.bridge.retired_monitor_count()
    }

    /// Non-destructively queries the unread message count on `Actor::mailbox` without
    /// popping any messages.
    pub fn probe_mailbox_len(&self) -> usize {
        {
            let mut g = self
                .bridge
                .to_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return 0;
            }
            if !self.bridge.scheduler_attached.load(Ordering::Acquire) {
                return g.messages.len();
            }
            g.probe_pending = true;
            g.probe_reply = None;
        }
        (self.wake_sched)();
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(len) = g.probe_reply.take() {
                return len;
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                g.probe_pending = false;
                return 0;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait(g)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Reads, or with `value` replaces, `key` in the actor's process dictionary.
    pub fn pdict(&self, key: RawWord, value: Option<DetachedTerm>) -> Option<Option<DetachedTerm>> {
        {
            let mut g = self
                .bridge
                .to_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.bridge.actor_killed.load(Ordering::Acquire)
                || !self.bridge.scheduler_attached.load(Ordering::Acquire)
            {
                return None;
            }
            g.pdict_done = false;
            g.pdict_reply = None;
        }
        if !self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::Pdict { key, value })
        {
            return None;
        }
        (self.wake_sched)();
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if g.pdict_done {
                g.pdict_done = false;
                return Some(g.pdict_reply.take());
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait(g)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Reads, or with `value` replaces, any compound [`DetachedTerm`] `key` in the
    /// actor's process dictionary using BEAM exact equality (`=:=`). Returns `None`
    /// when the bridge is closed or unattached.
    pub fn pdict_exact(
        &self,
        key: DetachedTerm,
        value: Option<DetachedTerm>,
    ) -> Option<Option<DetachedTerm>> {
        {
            let mut g = self
                .bridge
                .to_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.bridge.actor_killed.load(Ordering::Acquire)
                || !self.bridge.scheduler_attached.load(Ordering::Acquire)
            {
                return None;
            }
            g.pdict_done = false;
            g.pdict_reply = None;
        }
        if !self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::PdictExact { key, value })
        {
            return None;
        }
        (self.wake_sched)();
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if g.pdict_done {
                g.pdict_done = false;
                return Some(g.pdict_reply.take());
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait(g)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Waits up to `duration` on this thread bridge, waking immediately and returning
    /// `false` if the owning actor terminates or the bridge closes.
    #[must_use]
    pub fn sleep_with_cancel(&self, duration: Duration) -> bool {
        if duration.is_zero() {
            return !self.bridge.actor_killed.load(Ordering::Acquire);
        }
        let deadline = crate::instant_after(duration);
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return false;
            }
            let rem = time_until(deadline);
            if rem.is_zero() {
                return true;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait_timeout(g, rem)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Performs a shard-managed OTP `$gen_call` (`CallWaitEntry`) without popping
    /// unrelated mailbox messages. A call whose deadline passes before the scheduler
    /// starts it times out without being sent.
    pub fn call_gen_server(
        &self,
        target: RawWord,
        req_payload: DetachedTerm,
        deadline: CallDeadline,
    ) -> Option<CallWaitOutcome> {
        {
            let mut g = self
                .bridge
                .to_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g.call_outcome = None;
        }
        if !self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::StartCall {
                target,
                req_payload,
                deadline,
            })
        {
            return None;
        }
        (self.wake_sched)();
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(outcome) = g.call_outcome.take() {
                return Some(outcome);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait(g)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn pop_ready_msg(g: &mut ThreadInbox) -> Option<DetachedTerm> {
        while let Some(msg) = g.messages.pop_front() {
            if !g.retired_monitors.is_empty()
                && let Some(mon_ref) = extract_down_monitor_ref(&msg)
                && g.retired_monitors.remove(&mon_ref)
            {
                continue;
            }
            return Some(msg);
        }
        None
    }

    /// Synchronously tries to pop at most one ready message from `Actor::mailbox` without blocking.
    pub fn try_recv(&self) -> Option<DetachedTerm> {
        {
            let mut g = self
                .bridge
                .to_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(msg) = Self::pop_ready_msg(&mut g) {
                return Some(msg);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire)
                || !self.bridge.scheduler_attached.load(Ordering::Acquire)
            {
                return None;
            }
            g.try_pop_pending = true;
            g.try_pop_done = false;
        }
        (self.wake_sched)();
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while !g.try_pop_done && !self.bridge.actor_killed.load(Ordering::Acquire) {
            g = self
                .bridge
                .to_thread_cvar
                .wait(g)
                .unwrap_or_else(PoisonError::into_inner);
        }
        g.try_pop_pending = false;
        g.try_pop_done = false;
        Self::pop_ready_msg(&mut g)
    }

    /// Waits up to `timeout` for the next inbound message on explicit `RecvDemand`,
    /// returning `None` if the deadline expires or the actor terminates without leaving
    /// unclaimed messages outside `Actor::mailbox`.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<DetachedTerm> {
        if timeout.is_zero() {
            return self.try_recv();
        }
        let deadline = crate::instant_after(timeout);
        {
            let mut g = self
                .bridge
                .to_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(msg) = Self::pop_ready_msg(&mut g) {
                return Some(msg);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g.recv_demand = true;
        }
        if self.bridge.scheduler_attached.load(Ordering::Acquire) {
            (self.wake_sched)();
        }
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(msg) = Self::pop_ready_msg(&mut g) {
                g.recv_demand = false;
                return Some(msg);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                g.recv_demand = false;
                return None;
            }
            let rem = time_until(deadline);
            if rem.is_zero() {
                g.recv_demand = false;
                return None;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait_timeout(g, rem)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Runs `M:F(Args)` as this process on its scheduler, blocking this thread
    /// until it returns; `None` once the process has ended.
    pub fn apply_beam(
        &self,
        mod_name: String,
        fun_name: String,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
    ) -> Option<ApplyOutcome> {
        self.bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply_outcome = None;
        if !self
            .bridge
            .try_push_from_thread(ThreadOutboundEffect::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions,
            })
        {
            return None;
        }
        (self.wake_sched)();
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(outcome) = g.apply_outcome.take() {
                return Some(outcome);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g = self
                .bridge
                .to_thread_cvar
                .wait(g)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

const START_GATE_PENDING: u8 = 0;
const START_GATE_GO: u8 = 1;
const START_GATE_ABORT: u8 = 2;

/// One-shot handoff gate holding a newly spawned OS worker until the scheduler
/// shard attaches and commits its `ReadyHome` (`Go`), or cancelling it before
/// user code runs if an uncommitted [`ThreadHomeHandle`] drops (`Abort`).
#[derive(Clone, Debug)]
pub struct ThreadStartGate {
    inner: Arc<(Mutex<u8>, Condvar)>,
}

impl Default for ThreadStartGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ThreadStartGate {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(START_GATE_PENDING), Condvar::new())),
        }
    }

    /// Releases a waiting worker to start running user code if still pending.
    pub fn release_go(&self) {
        let mut state = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == START_GATE_PENDING {
            *state = START_GATE_GO;
            self.inner.1.notify_all();
        }
    }

    /// Aborts a waiting worker if `release_go` has not already run.
    pub fn abort(&self) {
        let mut state = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == START_GATE_PENDING {
            *state = START_GATE_ABORT;
            self.inner.1.notify_all();
        }
    }

    /// Blocks until released (`true` = `Go`) or aborted (`false` = `Abort`).
    #[must_use]
    pub fn wait_to_start(&self) -> bool {
        let mut state = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        while *state == START_GATE_PENDING {
            state = self
                .inner
                .1
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *state == START_GATE_GO
    }
}

pub struct ThreadHomeHandle {
    pub bridge: Arc<ThreadBridge>,
    pub outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
    pub start_gate: Option<ThreadStartGate>,
}

impl ThreadHomeHandle {
    pub fn new(bridge: Arc<ThreadBridge>) -> Self {
        bridge.attach_scheduler();
        Self {
            bridge,
            outcome_slot: None,
            start_gate: None,
        }
    }

    pub fn with_outcome(
        bridge: Arc<ThreadBridge>,
        outcome_slot: Option<Arc<Mutex<Option<AsyncFunOutcome>>>>,
    ) -> Self {
        bridge.attach_scheduler();
        Self {
            bridge,
            outcome_slot,
            start_gate: None,
        }
    }
}

impl Drop for ThreadHomeHandle {
    fn drop(&mut self) {
        if let Some(gate) = self.start_gate.take() {
            gate.abort();
        }
        self.bridge.notify_actor_terminated();
    }
}

#[cfg(test)]
mod async_handle_tests {
    use super::*;
    use crate::PidSlotDirectory;
    use std::task::Poll;

    fn poll_future<F: Future>(fut: Pin<&mut F>) -> Poll<F::Output> {
        let mut cx = core::task::Context::from_waker(std::task::Waker::noop());
        Future::poll(fut, &mut cx)
    }

    /// The previous value a `put` resolves to, as the immediate word it holds.
    fn poll_pdict_word(
        fut: Pin<&mut impl Future<Output = Option<DetachedTerm>>>,
    ) -> Poll<Option<RawWord>> {
        poll_future(fut).map(|previous| {
            previous.and_then(|term| match term {
                DetachedTerm::Immediate(word) => Some(word),
                _ => None,
            })
        })
    }

    #[test]
    fn overlapping_pdict_futures_resolve_to_their_own_results() {
        let dir = PidSlotDirectory::new(1, 10, 11, 12);
        let (mut home, handle) = AsyncFutureHome::external(RawWord::pid(0, 0), dir);
        let key = RawWord::small(1);
        let previous = DetachedTerm::immediate(RawWord::small(42));

        // Two overlapping operations: a read, then a replace.
        let mut get = handle.pdict(key, None);
        let mut put = handle.pdict(key, Some(DetachedTerm::immediate(RawWord::small(7))));
        assert!(matches!(poll_pdict_word(Pin::new(&mut get)), Poll::Pending));
        assert!(matches!(poll_pdict_word(Pin::new(&mut put)), Poll::Pending));

        // The driver drains both commands and completes each by its sequence.
        let cmds = home.drain_commands();
        let get_seq = match cmds.first() {
            Some(AsyncDriverCommand::Pdict { seq, .. }) => *seq,
            _ => panic!("first command is a pdict"),
        };
        let put_seq = match cmds.get(1) {
            Some(AsyncDriverCommand::Pdict { seq, .. }) => *seq,
            _ => panic!("second command is a pdict"),
        };
        home.deliver_pdict_value(get_seq, None);
        home.deliver_pdict_value(put_seq, Some(previous));

        // Each future resolves to its own operation's result, not to whichever
        // completion a shared slot holds.
        assert_eq!(poll_pdict_word(Pin::new(&mut get)), Poll::Ready(None));
        assert_eq!(
            poll_pdict_word(Pin::new(&mut put)),
            Poll::Ready(Some(RawWord::small(42))),
            "the put resolves to the previous value"
        );
    }

    #[test]
    fn dropped_pdict_future_discards_unread_reply() {
        let dir = PidSlotDirectory::new(1, 10, 11, 12);
        let (mut home, handle) = AsyncFutureHome::external(RawWord::pid(0, 0), dir);

        // Case 1: dropped before delivery -> reply ignored when delivered.
        let mut early = handle.pdict_exact(DetachedTerm::immediate(RawWord::small(1)), None);
        assert!(matches!(
            poll_pdict_word(Pin::new(&mut early)),
            Poll::Pending
        ));
        drop(early);
        let cmds = home.drain_commands();
        let early_seq = match cmds.first() {
            Some(AsyncDriverCommand::PdictExact { seq, .. }) => *seq,
            _ => panic!("expected PdictExact"),
        };
        home.deliver_pdict_value(early_seq, Some(DetachedTerm::immediate(RawWord::small(99))));

        // Case 2: delivered first, then dropped before polling -> entry removed on drop.
        let mut late = handle.pdict_exact(DetachedTerm::immediate(RawWord::small(2)), None);
        assert!(matches!(
            poll_pdict_word(Pin::new(&mut late)),
            Poll::Pending
        ));
        let cmds2 = home.drain_commands();
        let late_seq = match cmds2.first() {
            Some(AsyncDriverCommand::PdictExact { seq, .. }) => *seq,
            _ => panic!("expected PdictExact"),
        };
        home.deliver_pdict_value(late_seq, Some(DetachedTerm::immediate(RawWord::small(77))));
        drop(late);

        let g = home.shared.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(g.pdict_results.is_empty());
        assert!(g.pdict_cancelled.is_empty());
    }

    /// A waiter checks the inbox predicates while holding `to_thread` before it
    /// enters its condition-variable wait. The termination publication joins
    /// that mutex, so a publication cannot complete while a waiter holds it:
    /// one that checked the old predicate then cannot miss the notification.
    #[test]
    fn termination_publishes_under_the_inbox_wait_mutex() {
        let bridge = Arc::new(ThreadBridge::new());
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        // Hold the inbox mutex the way a parked waiter does.
        let hold = bridge.to_thread.lock().unwrap();
        let notifier = {
            let bridge = Arc::clone(&bridge);
            std::thread::spawn(move || {
                bridge.notify_actor_terminated();
                done_tx.send(()).expect("report publication");
            })
        };
        // The publication cannot finish while the mutex is held.
        for _ in 0..200_000 {
            if done_rx.try_recv().is_ok() {
                panic!("termination published without the inbox mutex");
            }
            if bridge.actor_killed.load(Ordering::Acquire) {
                panic!("termination flag stored without the inbox mutex");
            }
            core::hint::spin_loop();
        }
        drop(hold);
        notifier.join().expect("notifier finished");
        done_rx
            .recv_timeout(core::time::Duration::from_secs(10))
            .expect("publication completes once the mutex is free");
        assert!(bridge.actor_killed.load(Ordering::Acquire));
    }
}

#[cfg(test)]
mod gen_call_from_tests {
    use super::*;
    use crate::kernel::{alloc_local_ref_on_owner, read_local_ref_id};

    #[test]
    fn deferred_reply_survives_a_collection_of_the_call_heap() {
        let mut heap = RegionOwner::with_capacity(64, 64);
        let client = RawWord::pid(7, 1);
        let ref_id = alloc_kernel_ref_id();
        let tag = alloc_local_ref_on_owner(&mut heap, ref_id);
        let from = GenCallFrom::detach(&mut heap, client, tag);
        // Local pids and reference tags stay inline: no slab allocation.
        assert!(matches!(from.client, DetachedTerm::Immediate(_)));
        assert!(matches!(from.tag, DetachedTerm::InlineWords { .. }));
        assert_eq!(from.tag_ref_id(), Some(ref_id));
        assert_eq!(from.client_pid(), Some(client));

        // Nothing roots the original tag, so the collection reclaims it.
        let _ = heap.collect_minor(&mut [], None);
        assert_eq!(heap.young_used(), 0);

        let (mut outbound, mut alias_outbound) = (Vec::new(), Vec::new());
        from.push_reply(
            &mut heap,
            RawWord::small(42),
            &mut outbound,
            &mut alias_outbound,
        );
        assert!(alias_outbound.is_empty());
        let [(target, reply)] = outbound.as_slice() else {
            panic!("one reply to the caller pid");
        };
        assert_eq!(*target, client);
        let mut dst = RegionOwner::with_capacity(64, 64);
        let reply_w = reply.materialize_into(&mut dst);
        let reply_tag = read_owner_tuple_element(&dst, reply_w, 1);
        assert_eq!(read_local_ref_id(&dst, reply_tag), Some(ref_id));
        assert_eq!(
            read_owner_tuple_element(&dst, reply_w, 2),
            RawWord::small(42)
        );
    }

    fn cons(heap: &mut RegionOwner, head: RawWord, tail: RawWord) -> RawWord {
        heap.reserve_young(2);
        let idx = heap.young_top;
        heap.young[idx] = head;
        heap.young[idx + 1] = tail;
        heap.young_top = idx + 2;
        RawWord::direct(TAG_CONS, SPACE_YOUNG, idx)
    }

    #[test]
    fn otp_alias_tags_reply_through_the_alias() {
        let mut heap = RegionOwner::with_capacity(64, 64);
        let client = RawWord::pid(7, 1);
        let alias_id = alloc_kernel_ref_id() | crate::ALIAS_REF_FLAG;
        let alias_atom = RawWord::atom(1);
        // `[alias | Ref]` from `gen:call` with a timeout.
        let alias_ref = alloc_local_ref_on_owner(&mut heap, alias_id);
        let tag = cons(&mut heap, alias_atom, alias_ref);
        let from = GenCallFrom::detach(&mut heap, client, tag);
        assert_eq!(from.reply_route(), Some(GenReplyRoute::Alias(alias_id)));
        // `[[alias | Ref] | Extra]` from `gen:send_request/4` collections.
        let inner = cons(&mut heap, alias_atom, alias_ref);
        let nested = cons(&mut heap, inner, RawWord::nil());
        let from = GenCallFrom::detach(&mut heap, client, nested);
        assert_eq!(from.reply_route(), Some(GenReplyRoute::Alias(alias_id)));
        // A cons around a plain reference still answers the pid.
        let plain_ref = alloc_local_ref_on_owner(&mut heap, alloc_kernel_ref_id());
        let other = cons(&mut heap, alias_atom, plain_ref);
        let from = GenCallFrom::detach(&mut heap, client, other);
        assert_eq!(from.reply_route(), Some(GenReplyRoute::Pid(client)));
    }

    fn read_owner_tuple_element(heap: &RegionOwner, tuple: RawWord, pos: usize) -> RawWord {
        heap.with_turn_read(tuple, |read, bw| {
            read.tuple_element_1based(bw, pos).map(|e| e.raw())
        })
        .flatten()
        .expect("tuple element")
    }

    #[test]
    fn i64_codec_round_trips_full_signed_range_without_narrowing() {
        let mut heap = RegionOwner::with_capacity(8, 0);
        for &v in &[
            i64::MIN,
            dreamvm_core_word::SMALL_MIN - 1,
            dreamvm_core_word::SMALL_MIN,
            -1,
            0,
            42,
            dreamvm_core_word::SMALL_MAX,
            dreamvm_core_word::SMALL_MAX + 1,
            i64::MAX,
        ] {
            let w = v.encode_to_owner(&mut heap);
            assert_eq!(decode_from_owner::<i64>(&heap, w), Some(v), "value {v}");
            let det = v.encode_detached();
            let mut dst = RegionOwner::with_capacity(8, 0);
            let mat = det.materialize_into(&mut dst);
            assert_eq!(
                decode_from_owner::<i64>(&dst, mat),
                Some(v),
                "detached value {v}"
            );
        }
    }

    #[test]
    fn result_decoder_rejects_tuples_with_extra_fields() {
        let mut heap = RegionOwner::with_capacity(32, 0);
        let ok2 = Ok::<i64, i64>(7).encode_to_owner(&mut heap);
        assert_eq!(
            decode_from_owner::<Result<i64, i64>>(&heap, ok2),
            Some(Ok(7))
        );

        let bad3 = (RawWord::atom(ATOM_OK), 7_i64, 99_i64).encode_to_owner(&mut heap);
        assert_eq!(decode_from_owner::<Result<i64, i64>>(&heap, bad3), None);
    }

    #[test]
    fn byte_codec_reserves_young_space_without_losing_overflow_roots() {
        // Fill past the initial 16-word young heap in `encode_detached` BEFORE encoding
        // inline and shared binaries so both would spill to discarded overflow without
        // explicit `reserve_young`.
        let payload_small = vec![0xAB_u8; 56];
        let payload_large = vec![0xCD_u8; 128];
        let compound = (
            vec![1_i64; 10],
            payload_small.clone(),
            payload_large.clone(),
        );
        let det = compound.encode_detached();
        let mut dst = RegionOwner::with_capacity(64, 0);
        let mat = det.materialize_into(&mut dst);
        let decoded = decode_from_owner::<(Vec<i64>, Vec<u8>, Vec<u8>)>(&dst, mat)
            .expect("decode compound with inline and shared binaries");
        assert_eq!(
            decoded,
            (
                vec![1_i64; 10],
                payload_small.clone(),
                payload_large.clone()
            )
        );

        // Direct encode into an undersized RegionOwner must grow Young rather than
        // returning a dangling overflow root.
        let mut tiny = RegionOwner::with_capacity(1, 0);
        let small_w = payload_small.encode_to_owner(&mut tiny);
        let large_w = payload_large.encode_to_owner(&mut tiny);
        assert_eq!(small_w.ptr_space(), SPACE_YOUNG);
        assert_eq!(large_w.ptr_space(), SPACE_YOUNG);
        assert_eq!(
            decode_from_owner::<Vec<u8>>(&tiny, small_w),
            Some(payload_small)
        );
        assert_eq!(
            decode_from_owner::<Vec<u8>>(&tiny, large_w),
            Some(payload_large)
        );
    }

    #[test]
    fn service_home_rejects_malformed_from_tuple_and_non_pid_client() {
        struct Probe {
            calls: usize,
            infos: usize,
        }
        impl TypedGenServer for Probe {
            type CallReq = i64;
            type CallReply = i64;
            type CastMsg = i64;
            fn handle_call(
                &mut self,
                _from: &GenCallFrom,
                req: i64,
                _ctx: &mut ServiceCtx<'_>,
            ) -> CallAction<i64> {
                self.calls += 1;
                CallAction::Reply(req)
            }
            fn handle_info(&mut self, _msg: RawWord, _ctx: &mut ServiceCtx<'_>) -> CastAction {
                self.infos += 1;
                CastAction::Continue
            }
        }
        let mut home = ServiceHome {
            state: Probe { calls: 0, infos: 0 },
        };
        let mut heap = RegionOwner::with_capacity(64, 0);
        let (mut out, mut alias_out) = (Vec::new(), Vec::new());
        let self_pid = RawWord::pid(1, 1);
        let client_pid = RawWord::pid(2, 1);
        let tag_gen_call = 50_u32;
        let tag_gen_cast = 51_u32;

        // 3-element `From` tuple must fall through to `handle_info`.
        let bad_arity = (
            RawWord::atom(tag_gen_call),
            (client_pid, 1_i64, 2_i64),
            10_i64,
        )
            .encode_to_owner(&mut heap);
        home.step_message(
            self_pid,
            bad_arity,
            tag_gen_call,
            tag_gen_cast,
            &mut heap,
            &mut out,
            &mut alias_out,
        );
        assert_eq!((home.state.calls, home.state.infos), (0, 1));

        // Non-PID client in 2-element `From` must fall through to `handle_info`.
        let bad_client =
            (RawWord::atom(tag_gen_call), (99_i64, 1_i64), 10_i64).encode_to_owner(&mut heap);
        home.step_message(
            self_pid,
            bad_client,
            tag_gen_call,
            tag_gen_cast,
            &mut heap,
            &mut out,
            &mut alias_out,
        );
        assert_eq!((home.state.calls, home.state.infos), (0, 2));

        // Valid `{Pid, Tag}` enters `handle_call`.
        let good =
            (RawWord::atom(tag_gen_call), (client_pid, 1_i64), 10_i64).encode_to_owner(&mut heap);
        home.step_message(
            self_pid,
            good,
            tag_gen_call,
            tag_gen_cast,
            &mut heap,
            &mut out,
            &mut alias_out,
        );
        assert_eq!((home.state.calls, home.state.infos), (1, 2));
    }

    #[test]
    fn thread_timeouts_handle_unrepresentable_duration_without_panicking() {
        let pool = ThreadTierPool::new(1);
        let permit = pool
            .acquire_timeout(Duration::MAX)
            .expect("acquire permit with Duration::MAX");
        assert_eq!(pool.active_permits(), 1);
        drop(permit);
        assert_eq!(pool.active_permits(), 0);

        let bridge = Arc::new(ThreadBridge::new());
        let ctx = ThreadCtx::new(RawWord::pid(1, 1), Arc::clone(&bridge), Arc::new(|| {}));
        bridge.push_to_thread(DetachedTerm::immediate(RawWord::small(7)));
        let msg = ctx
            .recv_timeout(Duration::MAX)
            .expect("recv with Duration::MAX");
        assert!(matches!(msg, DetachedTerm::Immediate(w) if w == RawWord::small(7)));
    }

    #[test]
    fn thread_send_encoded_does_not_leak_local_heap_young_words() {
        let bridge = Arc::new(ThreadBridge::new());
        let mut ctx = ThreadCtx::new(RawWord::pid(1, 1), Arc::clone(&bridge), Arc::new(|| {}));
        let before = ctx.local_heap.young_used();
        for i in 0..32_i64 {
            ctx.send_encoded(RawWord::pid(2, 1), &(i, vec![0x55_u8; 80]));
        }
        assert_eq!(ctx.local_heap.young_used(), before);
        assert_eq!(bridge.drain_from_thread().len(), 32);
    }

    #[test]
    fn thread_send_encoded_preserves_local_heap_raw_word_custody() {
        let bridge = Arc::new(ThreadBridge::new());
        let mut ctx = ThreadCtx::new(RawWord::pid(1, 1), Arc::clone(&bridge), Arc::new(|| {}));
        let tuple_word = (7_i64, 42_i64).encode_to_owner(&mut ctx.local_heap);
        let mark = ctx.local_heap.young_used();

        ctx.send_encoded(RawWord::pid(2, 1), &tuple_word);

        assert_eq!(ctx.local_heap.young_used(), mark);
        assert_eq!(
            decode_from_owner::<(i64, i64)>(&ctx.local_heap, tuple_word),
            Some((7, 42))
        );
        let mut effects = bridge.drain_from_thread();
        assert_eq!(effects.len(), 1);
        let ThreadOutboundEffect::Send { payload, .. } = effects.pop().unwrap() else {
            panic!("expected outbound Send");
        };
        let mut dst = RegionOwner::with_capacity(16, 0);
        let mat = payload.materialize_into(&mut dst);
        assert_eq!(decode_from_owner::<(i64, i64)>(&dst, mat), Some((7, 42)));
    }

    #[test]
    fn pending_request_dropped_before_start_call_is_not_admitted() {
        let dir = crate::kernel::PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, target, _) = dir.reserve_pid_on(0);
        let (mut home, handle) = AsyncFutureHome::external(pid, dir);

        // Drop the future BEFORE the driver drains commands: neither StartCall nor
        // a RetiredRequest should be emitted.
        let req = handle.call_gen_server(target, DetachedTerm::immediate(RawWord::small(1)));
        drop(req);
        assert!(home.retired_sink.lock().unwrap().is_empty());
        assert!(home.drain_commands().is_empty());

        // When admitted first, dropping afterwards queues a RetiredRequest.
        let req2 = handle.call_gen_server(target, DetachedTerm::immediate(RawWord::small(2)));
        let drained = home.drain_commands();
        assert_eq!(drained.len(), 1);
        drop(req2);
        assert_eq!(home.retired_sink.lock().unwrap().len(), 1);
    }

    #[test]
    fn call_deadlines_are_infinite_pending_or_expired() {
        let infinite = CallDeadline::from_timeout(Duration::MAX);
        assert_eq!(infinite, CallDeadline::Infinite);
        assert_eq!(infinite.remaining_or_expired(), Some(None));

        let CallDeadline::At(at) = CallDeadline::from_timeout(Duration::from_secs(60)) else {
            panic!("a finite timeout has a deadline");
        };
        let pending = CallDeadline::At(at);
        let remaining = pending.remaining_or_expired().flatten().unwrap();
        assert!(!remaining.is_zero() && remaining <= Duration::from_secs(60));
        assert!(!pending.is_expired(at.checked_sub(Duration::from_nanos(1)).unwrap()));
        assert!(pending.is_expired(at));
        assert!(!infinite.is_expired(at));

        let expired = CallDeadline::from_timeout(Duration::ZERO);
        assert_eq!(expired.remaining_or_expired(), None);
    }

    #[test]
    fn virtual_clock_deadlines_ignore_host_time() {
        let on_virtual = |timeout| CallDeadline::for_clock(timeout, true);
        assert_eq!(on_virtual(Duration::MAX), CallDeadline::Infinite);
        let one_ms = on_virtual(Duration::from_micros(1));
        assert_eq!(one_ms, CallDeadline::RelativeMs(1));
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            one_ms.remaining_or_expired(),
            Some(Some(Duration::from_millis(1)))
        );
        assert!(!one_ms.is_expired(Instant::now()));

        let zero = on_virtual(Duration::ZERO);
        assert_eq!(zero.remaining_or_expired(), None);
        assert!(zero.is_expired(Instant::now()));
        assert!(matches!(
            CallDeadline::for_clock(Duration::from_millis(1), false),
            CallDeadline::At(_)
        ));
    }

    #[test]
    fn a_system_message_names_its_caller_with_a_pair() {
        let (system, exit) = (900, 901);
        let mut heap = RegionOwner::with_capacity(64, 0);
        let mut tuple = |elems: &[RawWord]| {
            let idx = heap.alloc_young(elems.len() + 1);
            heap.young[idx] = RawWord::tuple_header(elems.len());
            heap.young[idx + 1..=idx + elems.len()].copy_from_slice(elems);
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
        };
        let (tag, seven) = (RawWord::atom(system), RawWord::small(7));
        let pair = tuple(&[seven, seven]);
        let triple = tuple(&[seven, seven, seven]);
        let cases = [(pair, true), (triple, false), (seven, false)]
            .map(|(from, expected)| (tuple(&[tag, from, seven]), expected));
        for (msg, expected) in cases {
            let matched = is_sys_or_parent_exit_word(&heap, msg, None, system, exit);
            assert_eq!(matched, expected);
        }
    }

    #[test]
    fn a_fiber_monitor_is_recorded_with_its_activation() {
        let mut heap = RegionOwner::with_capacity(8, 0);
        let mut cold = None;
        let mut ctx = FiberCtx {
            self_pid: RawWord::local_pid(0, 1, 0),
            activation_id: 9,
            heap: &mut heap,
            mailbox: &mut crate::MailboxQueue::new(),
            msg_head: &mut 0,
            save_cursor: &mut 0,
            popped_traces: &mut Vec::new(),
            apply_outcome: None,
            call_outcome: None,
            accepted_down_refs: Vec::new(),
            outbound: &mut Vec::new(),
            traced_sends: None,
            cold: &mut cold,
        };
        assert_eq!(ctx.remove_monitor(5), None);
        let target = RawWord::local_pid(0, 1, 2);
        ctx.record_monitor(5, target);
        ctx.record_monitor(6, RawWord::NIL);
        let owners = |ctx: &FiberCtx<'_>| ctx.cold.as_ref().unwrap().fiber_monitor_owners.to_vec();
        assert_eq!(owners(&ctx), [(5, 9), (6, 9)]);

        assert_eq!(
            ctx.remove_monitor(5),
            Some(crate::OriginMonitor::by_id(5, target))
        );
        assert_eq!(ctx.remove_monitor(5), None);
        assert_eq!(owners(&ctx), [(6, 9)]);
        assert!(!ctx.cold.as_ref().unwrap().is_quiescent());
        assert!(ctx.remove_monitor(6).is_some());
        assert!(ctx.cold.as_ref().unwrap().is_quiescent());
    }

    #[test]
    fn an_expired_call_times_out_without_registering_or_sending() {
        for deadline in [
            CallDeadline::from_timeout(Duration::ZERO),
            CallDeadline::HostWatched(Instant::now()),
            CallDeadline::RelativeMs(0),
        ] {
            expired_call_times_out_unsent(deadline);
        }
    }

    fn expired_call_times_out_unsent(deadline: CallDeadline) {
        let dir = crate::kernel::PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, target, _) = dir.reserve_pid_on(0);
        let (mut home, handle) = AsyncFutureHome::external(pid, dir);
        let mut pending = handle.call_gen_server_timeout(
            target,
            DetachedTerm::immediate(RawWord::small(1)),
            deadline,
        );
        let Some(AsyncDriverCommand::StartCall {
            target,
            req_payload,
            deadline,
            cell,
        }) = home.drain_commands().pop()
        else {
            panic!("the call is queued");
        };
        let mut actor = crate::Actor::new_with_home(
            pid,
            crate::HomeTag::RustAsync,
            ExecutionHome::RustFuture(Box::new(home)),
            64,
            0,
        );
        let mut wheel = crate::LocalTimerWheel::new(0);
        let submitted = crate::prepare_call_wait_submission(
            &mut actor,
            &mut wheel,
            1,
            2,
            7,
            cell.alias_ref,
            cell.mon_ref,
            target,
            req_payload,
            deadline,
            CallWaitSink::Async(cell),
        );
        assert!(matches!(submitted, Err(CallWaitErr::Timeout)));

        let cold = actor.cold_mut();
        assert!(cold.active_wake_pending, "the caller runs again");
        assert!(cold.call_waits.is_empty());
        assert!(cold.active_aliases.is_empty());
        assert!(cold.outbound_monitors.is_empty());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut pending).poll(&mut cx),
            Poll::Ready(Err(CallWaitErr::Timeout))
        ));
    }
}
