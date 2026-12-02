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
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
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

use crate::kernel::{DetachedTerm, alloc_kernel_ref_id, pack_alias_ref_id};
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

impl BeamEncode for RawWord {
    #[inline(always)]
    fn encode_to_owner(&self, _owner: &mut RegionOwner) -> RawWord {
        *self
    }
}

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

/// Lock-free `O(1)` keys-tuple field-offset inline cache for decoding Rust structs from
/// BEAM `FlatMap`s / Elixir `%Struct{}` maps without hashing (`09` §2.2).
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
// 2. Same-Pid `SuspendedContinuation` (`apply` / `apply_caught`)
// ============================================================================

/// Result delivered back to a suspended Rust home when its same-pid `.beam` call completes.
#[derive(Clone, Debug)]
pub enum BoundaryOutcome {
    Returned(RawWord),
    Caught { class: RawWord, reason: RawWord },
}

/// Request from a Rust home to invoke a `.beam` `M:F(Args)` on the **exact same `Pid`**.
#[derive(Clone, Debug)]
pub struct BeamApplyRequest {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub args: Vec<RawWord>,
    pub catch_exceptions: bool,
}

/// Parked Rust home frame stored in `ColdSuspendedState` (`gate_bits::SUSPENDED_CONT`)
/// while `.beam` frames execute on top of the same `Actor` `Pid`.
pub struct SuspendedContinuation {
    pub parked_home_tag: HomeTag,
    pub parked_home: ExecutionHome,
    pub catch_exceptions: bool,
}

/// Trap payload signaling `SchedulerShard` to park the active `BeamHome` and enter a
/// same-pid async Captured Rust Fun (`node.fun_async`).
pub const ASYNC_NATIVE_FUN_TRAP_PAYLOAD: u64 = 0xD3EA_AF00_0000_0001;

/// Outcome written by an async Captured Rust Fun before its `AsyncFutureHome` completes.
#[derive(Clone, Debug)]
pub enum AsyncFunOutcome {
    Returned(crate::DetachedTerm),
    Raised {
        class_atom: u32,
        reason: crate::DetachedTerm,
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

/// Staged async `NativeCallable` invocation waiting for `SchedulerShard` to swap `BeamHome` -> `RustFuture`.
pub struct PendingAsyncFunStart {
    pub factory: BoxedAsyncFunFactory,
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub is_tail: bool,
    pub tail_dealloc: Option<usize>,
    pub call_pc: u32,
}

/// Return metadata saved when a `BeamHome` suspends into a same-pid async `NativeCallable`.
pub struct AsyncFunBeamFrame {
    pub outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>>,
    pub is_tail: bool,
    pub tail_dealloc: Option<usize>,
    pub call_pc: u32,
}

/// Resumption action executed on `BeamHome` when its same-pid async `NativeCallable` finishes.
pub enum AsyncFunResume {
    Returned {
        val: crate::DetachedTerm,
        is_tail: bool,
        tail_dealloc: Option<usize>,
        call_pc: u32,
    },
    Raised {
        class_atom: u32,
        reason: crate::DetachedTerm,
        call_pc: u32,
    },
}

// ============================================================================
// 3. Home 1 — `AsyncFutureHome` + Drop-Safe `PendingRequest` (`RequestCancelCell`)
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

pub struct RequestCancelCell {
    state: AtomicU8,
    pub alias_ref: u64,
    pub mon_ref: u64,
    pub target_pid: RawWord,
    reply_slot: Mutex<Option<Result<DetachedTerm, DetachedTerm>>>,
    retired_sink: Arc<Mutex<Vec<RetiredRequest>>>,
    external_poke: Option<Waker>,
}

impl RequestCancelCell {
    /// Transitions a queued `StartCall` to `ACTIVE`. Returns `false` if the
    /// `PendingRequest` was already dropped before the driver admitted it.
    pub(crate) fn try_activate(&self) -> bool {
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
            *self.reply_slot.lock().unwrap() = Some(Ok(val));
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
            *self.reply_slot.lock().unwrap() = Some(Err(reason));
            true
        } else {
            false
        }
    }
}

/// Drop-safe `$gen_call` future (`03` & `09`): dropping `PendingRequest` before completion
/// atomically marks `RequestCancelCell` `CANCELLED`. If the driver has not yet admitted the
/// queued `StartCall`, it is dropped without installing an alias or monitor; if already
/// admitted, a `RetiredRequest` is queued (and an external driver woken) so the owning
/// `Actor` immediately deactivates its alias, demonitors `target_pid`, and flushes any racing
/// `'DOWN'` / reply BEFORE reusing its `MailboxQueue`!
pub struct PendingRequest {
    cell: Arc<RequestCancelCell>,
}

impl Future for PendingRequest {
    type Output = Result<DetachedTerm, DetachedTerm>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(res) = self.cell.reply_slot.lock().unwrap().take() {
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
                        self.cell.retired_sink.lock().unwrap().push(RetiredRequest {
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

/// Wakes an async home's actor: an outside waker (a Tokio timer or I/O
/// readiness) asks the actor's scheduler to poll the future again.
struct AsyncTaskWaker {
    dir: Arc<crate::kernel::PidSlotDirectory>,
    /// The actor's pid word; it follows [`AsyncFutureHome::set_pid`].
    pid: AtomicU64,
}

impl Wake for AsyncTaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let _ = self.dir.send_signal(
            RawWord(self.pid.load(Ordering::Acquire)),
            crate::kernel::SignalEnvelope::PollHome,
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
}

struct AsyncSharedMailbox {
    self_pid: RawWord,
    commands: VecDeque<AsyncDriverCommand>,
    inbound_msgs: VecDeque<DetachedTerm>,
    waiting_for_msg: bool,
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
    /// Completed [`AsyncHandle::pdict`] results by sequence; an abandoned
    /// future's entry stays until the actor ends.
    pdict_results: Vec<(u64, Option<DetachedTerm>)>,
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
        self.inner.lock().unwrap().self_pid
    }

    /// Queues `command` for the driver; an external home also asks for a turn.
    fn push_command(&self, command: AsyncDriverCommand) {
        self.update_and_poke(|g| g.commands.push_back(command));
    }

    /// Applies `update` to the shared state; an external home also asks for
    /// a turn so its driver sees the change.
    fn update_and_poke(&self, update: impl FnOnce(&mut AsyncSharedMailbox)) {
        let poke = {
            let mut g = self.inner.lock().unwrap();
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
        if let Some(side) = self.inner.lock().unwrap().external.as_mut() {
            side.waker = Some(waker.clone());
        }
    }

    /// Whether the actor behind an external home has terminated.
    pub fn is_closed(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .external
            .as_ref()
            .is_some_and(|side| side.closed)
    }

    /// Ends an external home normally once its body has returned. Commands
    /// queued before it still run first.
    pub fn finish(&self) {
        let poke = self.inner.lock().unwrap().external.as_mut().map(|side| {
            side.finished = true;
            side.poke.clone()
        });
        if let Some(poke) = poke {
            poke.wake();
        }
    }

    /// The next mailbox message already delivered to this home, without waiting.
    pub fn try_recv(&self) -> Option<DetachedTerm> {
        self.inner.lock().unwrap().inbound_msgs.pop_front()
    }

    pub fn recv(&self) -> impl Future<Output = DetachedTerm> + '_ {
        core::future::poll_fn(|_cx| {
            let mut g = self.inner.lock().unwrap();
            if let Some(msg) = g.inbound_msgs.pop_front() {
                g.waiting_for_msg = false;
                Poll::Ready(msg)
            } else {
                g.waiting_for_msg = true;
                Poll::Pending
            }
        })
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

    /// Starts an OTP `$gen_call` (`{'$gen_call', {self(), AliasRef}, req}`) backed by a
    /// Drop-safe `PendingRequest` (`monitor` + one-shot `alias`).
    pub fn call_gen_server(&self, target: RawWord, req_payload: DetachedTerm) -> PendingRequest {
        let (self_pid, external_poke) = {
            let g = self.inner.lock().unwrap();
            (
                g.self_pid,
                g.external.as_ref().map(|side| side.poke.clone()),
            )
        };
        let (sched_id, _, slot_idx) = self_pid.as_pid().unwrap_or((0, 1, 0));
        let cell = Arc::new(RequestCancelCell {
            state: AtomicU8::new(REQ_STATE_QUEUED),
            alias_ref: pack_alias_ref_id(sched_id, slot_idx, true),
            mon_ref: alloc_kernel_ref_id(),
            target_pid: target,
            reply_slot: Mutex::new(None),
            retired_sink: Arc::clone(&self.retired_sink),
            external_poke,
        });
        self.push_command(AsyncDriverCommand::StartCall {
            target,
            req_payload,
            cell: Arc::clone(&cell),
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
        let mut command = Some(value);
        let mut seq = None;
        core::future::poll_fn(move |_cx| {
            let Some(seq) = seq else {
                // The sequence rides the command, so overlapping futures keep
                // their own pairing.
                self.update_and_poke(|g| {
                    let taken = g.pdict_next;
                    g.pdict_next += 1;
                    g.commands.push_back(AsyncDriverCommand::Pdict {
                        key,
                        value: command.take().expect("queued on the first poll only"),
                        seq: taken,
                    });
                    seq = Some(taken);
                });
                return Poll::Pending;
            };
            let mut g = self.inner.lock().unwrap();
            let at = g.pdict_results.iter().position(|(s, _)| *s == seq);
            match at {
                Some(at) => {
                    let (_, previous) = g.pdict_results.swap_remove(at);
                    Poll::Ready(previous)
                }
                None => Poll::Pending,
            }
        })
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`** via
    /// `SuspendedContinuation`; an exception's reason is the result.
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
                Err((_, reason)) => reason,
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
            });
            self.id = Some(armed);
            return Poll::Pending;
        };
        let mut g = self.handle.inner.lock().unwrap();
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
        let mut g = self.handle.inner.lock().unwrap();
        if let Some(at) = g.sleeps.fired.iter().position(|&fired| fired == id) {
            g.sleeps.fired.swap_remove(at);
        } else {
            g.sleeps.cancelled.push(id);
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
    type Output = Result<DetachedTerm, (RawWord, DetachedTerm)>;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(command) = self.command.take() {
            let mut assigned = 0;
            self.handle.update_and_poke(|g| {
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
        let mut g = self.handle.inner.lock().unwrap();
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
        let mut g = self.handle.inner.lock().unwrap();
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

pub struct ActivePendingCall {
    pub alias_ref: u64,
    pub mon_ref: u64,
    pub target_pid: RawWord,
    pub cell: Arc<RequestCancelCell>,
}

/// Home 1 (`HomeTag::RustAsync`): standard Rust `Future` state machine executing directly
/// inside an `Actor` slot.
pub struct AsyncFutureHome {
    future: Pin<Box<dyn Future<Output = RawWord> + Send>>,
    waker_state: Arc<AsyncTaskWaker>,
    shared: Arc<Mutex<AsyncSharedMailbox>>,
    pub retired_sink: Arc<Mutex<Vec<RetiredRequest>>>,
    pub active_calls: Vec<ActivePendingCall>,
    pub pinned_roots: Vec<RawWord>,
    /// `(deadline_ms, id)` of the body's sleeps that have not fired.
    sleeps: Vec<(u64, u64)>,
    /// The deadline the actor's one wheel timer is armed for.
    armed_deadline: Option<u64>,
}

impl AsyncFutureHome {
    pub fn new<F, Fut>(pid: RawWord, dir: Arc<crate::kernel::PidSlotDirectory>, factory: F) -> Self
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        Self::build(pid, dir, false, factory)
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
        let home = Self::build(pid, dir, true, |handle| {
            let shared = Arc::clone(&handle.inner);
            caller_handle = Some(handle);
            core::future::poll_fn(move |_cx| {
                let finished = shared
                    .lock()
                    .unwrap()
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
        pid: RawWord,
        dir: Arc<crate::kernel::PidSlotDirectory>,
        external: bool,
        factory: F,
    ) -> Self
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        let waker_state = Arc::new(AsyncTaskWaker {
            dir,
            pid: AtomicU64::new(pid.0),
        });
        let shared = Arc::new(Mutex::new(AsyncSharedMailbox {
            self_pid: pid,
            commands: VecDeque::new(),
            inbound_msgs: VecDeque::new(),
            waiting_for_msg: false,
            sleeps: SleepRequests::default(),
            apply_next: 0,
            apply_queue: VecDeque::new(),
            apply_running: None,
            apply_results: Vec::new(),
            pdict_next: 0,
            pdict_results: Vec::new(),
            external: external.then(|| ExternalSide {
                waker: None,
                poke: Waker::from(Arc::clone(&waker_state)),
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
            future: fut,
            waker_state,
            shared,
            retired_sink,
            active_calls: Vec::new(),
            pinned_roots: Vec::new(),
            sleeps: Vec::new(),
            armed_deadline: None,
        }
    }

    /// Whether a caller's executor, not the scheduler, polls this home's body.
    pub fn is_external(&self) -> bool {
        self.shared.lock().unwrap().external.is_some()
    }

    /// Wakes the caller polling an external body, after a scheduler turn
    /// delivered messages or completions to it.
    pub fn wake_external(&self) {
        let waker = self
            .shared
            .lock()
            .unwrap()
            .external
            .as_mut()
            .and_then(|side| side.waker.take());
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn set_pid(&mut self, pid: RawWord) {
        self.waker_state.pid.store(pid.0, Ordering::Release);
        self.shared.lock().unwrap().self_pid = pid;
    }

    pub fn deliver_apply_outcome(&mut self, res: Result<DetachedTerm, (RawWord, DetachedTerm)>) {
        let mut g = self.shared.lock().unwrap();
        if let Some(id) = g.apply_running.take() {
            g.apply_results.push((id, res));
        }
    }

    /// Whether another same-pid [`ApplyBeam`] request is queued behind the active one.
    pub fn has_pending_apply(&self) -> bool {
        let g = self.shared.lock().unwrap();
        g.apply_running.is_none() && !g.apply_queue.is_empty()
    }

    /// Completes the [`AsyncHandle::pdict`] with sequence `seq` with the
    /// previous value.
    pub fn deliver_pdict_value(&mut self, seq: u64, previous: Option<DetachedTerm>) {
        self.shared
            .lock()
            .unwrap()
            .pdict_results
            .push((seq, previous));
    }

    /// The actor's wheel timer fired; the next turn fires the sleeps now due.
    pub fn notify_timer_fired(&mut self) {
        self.armed_deadline = None;
    }

    /// Times the sleeps the body armed, forgets those it dropped, and fires
    /// those due by `wheel`'s clock. While `arm` holds, `timer`, the actor's one
    /// wheel timer, is kept for the earliest sleep left; otherwise it is
    /// cancelled, as before a same-pid apply, whose BEAM code may need it.
    /// Returns whether a sleep fired.
    pub fn settle_sleeps(
        &mut self,
        wheel: &mut crate::LocalTimerWheel,
        timer: &mut crate::TimerToken,
        pid: RawWord,
        arm: bool,
    ) -> bool {
        let now = u64::try_from(wheel.now().as_millis()).unwrap_or(u64::MAX);
        let mut g = self.shared.lock().unwrap();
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
        let earliest = arm
            .then(|| self.sleeps.iter().map(|&(deadline, _)| deadline).min())
            .flatten();
        if earliest != self.armed_deadline {
            if timer.is_some() {
                let _ = wheel.cancel(*timer);
            }
            *timer = earliest.map_or(crate::TimerToken::NONE, |deadline| {
                wheel.schedule_at(deadline, pid.0)
            });
            self.armed_deadline = earliest;
        }
        fired
    }

    pub fn push_inbound_msg(&mut self, msg: DetachedTerm) {
        self.shared.lock().unwrap().inbound_msgs.push_back(msg);
    }

    /// Takes the mailbox messages the body has not received yet, oldest first.
    pub fn take_inbound_msgs(&mut self) -> Vec<DetachedTerm> {
        self.shared.lock().unwrap().inbound_msgs.drain(..).collect()
    }

    pub fn drain_commands(&mut self) -> Vec<AsyncDriverCommand> {
        let mut g = self.shared.lock().unwrap();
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

    pub fn has_buffered_inbound(&self) -> bool {
        !self.shared.lock().unwrap().inbound_msgs.is_empty()
    }
}

impl Drop for AsyncFutureHome {
    /// The actor is gone: an external body learns its process closed.
    fn drop(&mut self) {
        let waker = self.shared.lock().ok().and_then(|mut g| {
            g.external.as_mut().and_then(|side| {
                side.closed = true;
                side.waker.take()
            })
        });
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
    WaitRecv,
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<RawWord>,
        catch_exceptions: bool,
        /// Mail the fiber took but has not received, oldest first; the apply
        /// receives it ahead of the rest of the mailbox.
        unread: Vec<RawWord>,
    },
    Done(RawWord),
}

pub struct FiberCtx<'a> {
    pub self_pid: RawWord,
    pub heap: &'a mut RegionOwner,
    pub next_message: Option<RawWord>,
    pub apply_outcome: Option<BoundaryOutcome>,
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
}

/// Scheduler-pinned (`pinned = true`) yielding coroutine whose live `RawWord` roots are
/// traced and rewritten across Minor GC cycles via `pinned_roots_mut`.
pub trait FiberCoroutine: Send + 'static {
    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep;

    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        &mut []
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
        let mut g = self.mtx.lock().unwrap();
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

    /// Acquires a permit, waiting up to `timeout`. A `timeout` that cannot be
    /// added to `Instant::now()` (unrepresentable far-future deadline) waits
    /// without panicking until a permit becomes available.
    pub fn acquire_timeout(self: &Arc<Self>, timeout: Duration) -> Option<ThreadPermit> {
        let deadline = Instant::now().checked_add(timeout);
        let mut g = self.mtx.lock().unwrap();
        while *g >= self.max_threads {
            g = match deadline {
                Some(deadline) => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return None;
                    }
                    self.cvar.wait_timeout(g, rem).unwrap().0
                }
                None => self.cvar.wait(g).unwrap(),
            };
        }
        *g += 1;
        self.active.store(*g, Ordering::Release);
        Some(ThreadPermit {
            pool: Arc::clone(self),
            released: false,
        })
    }

    fn release_after_drain(&self) {
        let mut g = self.mtx.lock().unwrap();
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
    /// Run `M:F(Args)` as this process; the thread waits for the outcome.
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
        /// Mail the thread took but has not received, oldest first; the apply
        /// receives it ahead of the rest of the mailbox.
        unread: Vec<DetachedTerm>,
    },
    FinishedOk(DetachedTerm),
    FinishedExit(DetachedTerm),
}

/// A same-pid apply's result: the return value, or a caught `(Class, Reason)`.
pub type ApplyOutcome = Result<DetachedTerm, (RawWord, DetachedTerm)>;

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

/// What the scheduler hands its thread: mailbox messages, apply outcomes, and
/// private monitor references retired by the thread that must be dropped at the
/// bridge if a racing `'DOWN'` arrives before `Demonitor` runs.
#[derive(Default)]
struct ThreadInbox {
    messages: VecDeque<DetachedTerm>,
    apply_outcome: Option<ApplyOutcome>,
    retired_monitors: HashSet<u64>,
}

pub struct ThreadBridge {
    to_thread: Mutex<ThreadInbox>,
    to_thread_cvar: Condvar,
    from_thread: Mutex<VecDeque<ThreadOutboundEffect>>,
    actor_killed: AtomicBool,
    pub drain_idle_completed: AtomicBool,
}

impl Default for ThreadBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl ThreadBridge {
    pub fn new() -> Self {
        Self {
            to_thread: Mutex::new(ThreadInbox::default()),
            to_thread_cvar: Condvar::new(),
            from_thread: Mutex::new(VecDeque::new()),
            actor_killed: AtomicBool::new(false),
            drain_idle_completed: AtomicBool::new(false),
        }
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

    /// Completes the thread's pending [`ThreadCtx::apply_beam`].
    pub fn push_apply_outcome(&self, outcome: ApplyOutcome) {
        self.to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply_outcome = Some(outcome);
        self.to_thread_cvar.notify_all();
    }

    pub fn push_from_thread(&self, eff: ThreadOutboundEffect) {
        self.from_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(eff);
    }

    /// Publishes the actor's end to a thread waiting on this bridge. The flag
    /// is written under the inbox mutex, whose predicates the waiters check
    /// before entering their condition-variable wait, so a waiter that checked
    /// the old predicate cannot miss the notification between its check and
    /// its wait.
    pub fn notify_actor_terminated(&self) {
        let inbox = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.actor_killed.store(true, Ordering::Release);
        drop(inbox);
        self.to_thread_cvar.notify_all();
    }

    pub fn drain_from_thread(&self) -> Vec<ThreadOutboundEffect> {
        self.from_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Takes back the messages handed to the thread that it has not received,
    /// dropping any retired private `'DOWN'` messages still sitting in the inbox.
    pub fn take_messages(&self) -> Vec<DetachedTerm> {
        let mut g = self
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if g.retired_monitors.is_empty() {
            return g.messages.drain(..).collect();
        }
        let mut out = Vec::with_capacity(g.messages.len());
        while let Some(msg) = g.messages.pop_front() {
            if let Some(mon_ref) = extract_down_monitor_ref(&msg)
                && g.retired_monitors.remove(&mon_ref)
            {
                continue;
            }
            out.push(msg);
        }
        out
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

    pub fn send(&self, to: SentTo, payload: DetachedTerm) {
        self.bridge
            .from_thread
            .lock()
            .unwrap()
            .push_back(ThreadOutboundEffect::Send { to, payload });
        (self.wake_sched)();
    }

    pub fn alias_send(&self, alias_ref: u64, payload: DetachedTerm) {
        self.bridge
            .from_thread
            .lock()
            .unwrap()
            .push_back(ThreadOutboundEffect::AliasSend { alias_ref, payload });
        (self.wake_sched)();
    }

    pub fn send_encoded<T: BeamEncode>(&mut self, target: RawWord, val: &T) {
        let mark = self.local_heap.young_mark();
        let word = val.encode_to_owner(&mut self.local_heap);
        let det = DetachedTerm::from_owner(&mut self.local_heap, word);
        self.local_heap.rewind_young(mark);
        self.send(SentTo::Process(target), det);
    }

    pub fn effect(&self, effect: ProcessEffect) {
        self.bridge
            .from_thread
            .lock()
            .unwrap()
            .push_back(ThreadOutboundEffect::Effect(effect));
        (self.wake_sched)();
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

    /// Waits up to `timeout` for the next inbound message, returning `None` if
    /// the deadline expires or the actor terminates. An unrepresentable
    /// far-future `timeout` (`Instant::now().checked_add(timeout).is_none()`)
    /// waits until a message arrives or the actor terminates without panicking.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<DetachedTerm> {
        let deadline = Instant::now().checked_add(timeout);
        let mut g = self
            .bridge
            .to_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(msg) = g.messages.pop_front() {
                if !g.retired_monitors.is_empty()
                    && let Some(mon_ref) = extract_down_monitor_ref(&msg)
                    && g.retired_monitors.remove(&mon_ref)
                {
                    continue;
                }
                return Some(msg);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g = match deadline {
                Some(deadline) => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return None;
                    }
                    self.bridge
                        .to_thread_cvar
                        .wait_timeout(g, rem)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .bridge
                    .to_thread_cvar
                    .wait(g)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

impl ThreadCtx {
    /// Runs `M:F(Args)` as this process on its scheduler, blocking this thread
    /// until it returns; `None` once the process has ended. `unread` is mail
    /// the caller took but has not received, oldest first: the apply receives
    /// it, then the messages still waiting for this thread, then the mailbox.
    pub fn apply_beam(
        &self,
        mod_name: String,
        fun_name: String,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
        unread: Vec<DetachedTerm>,
    ) -> Option<ApplyOutcome> {
        self.bridge.to_thread.lock().unwrap().apply_outcome = None;
        self.bridge
            .from_thread
            .lock()
            .unwrap()
            .push_back(ThreadOutboundEffect::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions,
                unread,
            });
        (self.wake_sched)();
        let mut g = self.bridge.to_thread.lock().unwrap();
        loop {
            if let Some(outcome) = g.apply_outcome.take() {
                return Some(outcome);
            }
            if self.bridge.actor_killed.load(Ordering::Acquire) {
                return None;
            }
            g = self.bridge.to_thread_cvar.wait(g).unwrap();
        }
    }
}

pub struct ThreadHomeHandle {
    pub bridge: Arc<ThreadBridge>,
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
}
