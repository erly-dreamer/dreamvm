#![forbid(unsafe_code)]
#![allow(clippy::duplicated_attributes)]

//! Wave 4.0 Zero-Alloc v1 `#[bif]` Compatibility Surface & Cold-Outcome Side-Slot (`compat_v1_shim`).
//!
//! Bridges all `805` production v1 `#[bif]` registrations (`656` stateless + `142` process-aware +
//! `7` `persistent_term`) directly over [`BifCtx<'call>`], [`BifVal<'call>`], and single-register
//! `%rax` [`BifRet<'call>`] with:
//! - **Zero `TermDocument` / `OwnedTerm` heap staging** on the 99.9% fast path (`0` `sret` spills!),
//! - **Cold-outcome side-slot** (`BifColdOutcome` in `CompatCallFrame`, `0 B` alloc on value/fast-error),
//! - **16 B `Copy` `CompatTermRef<'call>`** supporting `TAG_OVERFLOW` (`0b111`), `HDR_BIG_INT`,
//!   content-hashed `HAMT` (`> 32` keys) via `erly-term-hash` + `beam_eq_exact`, `ColdResourceTable`,
//!   and iterative `try_fold_list`,
//! - **`CompatYoungCursorWriter`** streaming directly into `Young` (spilling seamlessly to
//!   `OverflowScratch` on capacity), and
//! - **Zero-`Arc` `CompatProcessBifHost`** dispatching stateless and process-aware v1 BIFs through
//!   the uniform `CoreBifFn` ABI.

use core::any::Any;
use core::cell::{Cell, RefCell};
use core::cmp::Ordering;
use core::fmt;
use core::future::Future;
use core::hint::cold_path;
use core::marker::PhantomData;
use core::pin::Pin;
use std::borrow::Cow;
use std::collections::HashMap;
use std::mem::DropGuard;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrd};
use std::sync::{Arc, LazyLock, OnceLock};

use dreamvm_core_heap::bigint::{
    bigint_to_f64_in_heap, from_i64, from_sign_and_limbs, from_u64, is_integer_in_heap,
    to_i64_in_heap,
};
use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::cold_resources::{
    ColdKind, ColdResourceTable, MagicRefPayload, ResourceArc, ResourceDtor,
    alloc_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::compare::{
    beam_cmp_in_heap_with_atom_table, beam_eq_arith_in_heap, beam_eq_exact_in_heap,
};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, map_put_raw};
use dreamvm_core_heap::origin_alloc::{Binary, OriginAlloc};
use dreamvm_core_heap::region::{
    BinBacking, HeaderLayout, HeapErr, HeapMut, OffHeapBinTable, OverflowScratch, RegionOwner,
    TrackedBinBox, decode_header_layout,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW,
    ERR_SENTINEL_TAG, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_LOCAL_REF, HDR_NATIVE_REC,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, IMM_BYTE_MASK, IMM_PID_TAG,
    IMM_PORT_TAG, RawWord, SMALL_MAX, SMALL_MIN, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK,
    TAG_OVERFLOW, TAG_TUPLE,
};
use erly_term_hash::{
    BigInteger, BitString as HashBitString, HashError, TermSource, TermView, make_hash2,
};

use crate::nif_rustler_bridge::{DetachedTermSlab, ResourceTableRef, is_immediate_word};
use crate::registry::CoreBifEnv;
use crate::{BifCtx, BifErr, BifRet, BifVal};

// ============================================================================
// Constants, Limits, & Sentinel Codes
// ============================================================================

/// Sentinel error subcode packed into `((COLD_ERR_CODE as u64) << 8) | ERR_SENTINEL_TAG` (`0x67D`)
/// whenever a v1 `#[bif]` transfers control via [`BifColdOutcome`].
pub const COLD_ERR_CODE: u8 = 6;

const COLD_SENTINEL_RAW: u64 = ((COLD_ERR_CODE as u64) << 8) | ERR_SENTINEL_TAG;

/// Maximum binary allocation accepted by compatibility builders (`256 MiB`).
pub const MAX_COMPAT_BINARY_BYTES: usize = 256 * 1024 * 1024;

/// Maximum container (list / map) length accepted by compatibility builders (`16M` entries).
pub const MAX_COMPAT_CONTAINER_LEN: usize = 16 * 1024 * 1024;

/// Maximum tuple arity accepted by compatibility builders (`16M` elements, matching OTP).
pub const MAX_COMPAT_TUPLE_ARITY: usize = 16 * 1024 * 1024;

/// Maximum `BigInt` limb count (`~128 MiB`, matching `dreamvm-core-heap::bigint`).
pub const MAX_COMPAT_BIGINT_LIMBS: usize = 1 << 24;

/// Maximum atom character length per OTP specification.
pub const MAX_ATOM_CHARS: usize = 255;

const SMALL_PIN_PAGE_SLOTS: usize = 64;
const REFC_PIN_PAGE_SLOTS: usize = 16;
const ON_HEAP_BIN_LIMIT: usize = 64;
const CURSOR_INLINE_STACK_CAP: usize = 16;
const CURSOR_INLINE_TUPLE_CAP: usize = 4;

static NEXT_COMPAT_REF_ID: AtomicU64 = AtomicU64::new(0x2000_0000);
static PROBE_BOOTSTRAP_ATOMS: LazyLock<AtomTable> = LazyLock::new(AtomTable::with_bootstrap);

thread_local! {
    static PENDING_COLD_OUTCOME: RefCell<Option<Box<BifColdOutcome>>> = const { RefCell::new(None) };
}

/// Takes any cold outcome stashed by a bare `CoreBifFn` trampoline when `%rax == 0x67D`.
#[must_use]
pub fn take_pending_cold_outcome() -> Option<Box<BifColdOutcome>> {
    PENDING_COLD_OUTCOME.with(|cell| cell.borrow_mut().take())
}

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
fn decode_layout_ext(hdr: u64) -> Option<HeaderLayout> {
    let sub = hdr & HDR_SUBTAG_MASK;
    if sub == HDR_COLD_HANDLE {
        return Some(HeaderLayout {
            total_words: 2,
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: false,
        });
    }
    if sub == HDR_NATIVE_REC {
        let fields = RawWord::header_payload(hdr);
        return Some(HeaderLayout {
            total_words: 2 + fields,
            traced_start: 1,
            traced_end: 2 + fields,
            marks_refc_bin: false,
        });
    }
    decode_header_layout(hdr)
}

/// Typed argument projection rejection for [`CompatBifArgs`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum CompatArgErr {
    OutOfRange = 1,
    InvalidTerm = 2,
}

/// Typed builder rejection for [`CompatNativeBuild`] & [`CompatYoungCursorWriter`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum CompatBuildErr {
    BadArg = 1,
    BadMap = 2,
    BadKey = 3,
    SystemLimit = 4,
    NoResourceTable = 5,
    CursorUnderflow = 6,
    UnclosedContainer = 7,
}

impl CompatBuildErr {
    #[inline(always)]
    pub const fn into_bif_err(self) -> BifErr {
        match self {
            Self::BadMap => BifErr::BadMap,
            Self::BadKey => BifErr::BadKey,
            Self::SystemLimit => BifErr::SystemLimit,
            Self::BadArg
            | Self::NoResourceTable
            | Self::CursorUnderflow
            | Self::UnclosedContainer => BifErr::BadArg,
        }
    }
}

// ============================================================================
// Cold-Outcome Side-Slot & Single-Register `%rax` `CompatOutcome<'call>`
// ============================================================================

/// Erlang exception class (`error`, `exit`, `throw`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExcClass {
    Error = 1,
    Exit = 2,
    Throw = 3,
}

/// OTP's `register/2` extended error-info cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompatRegisterCause {
    None,
    RegisteredName,
    NotAlive,
}

impl CompatRegisterCause {
    #[must_use]
    pub const fn atom_name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RegisteredName => "registered_name",
            Self::NotAlive => "notalive",
        }
    }
}

/// Structured exception specification matching `dreamvm-bif-traits::ExceptionSpec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatExceptionSpec {
    Badarg,
    BadOption,
    BadType,
    TimerTime,
    RegisterCause(CompatRegisterCause),
    Session,
    Badarith,
    FunctionClause,
    SystemLimit,
    NoRuntime,
    ErrorName(&'static str),
    CookieDistributionNotStarted,
    NifError,
    SocketInvalidState,
    SocketInvalidHow,
    SocketInvalidData,
    CryptoNifError {
        file: &'static str,
        kind: &'static str,
        line: i64,
        argument: i64,
        message: &'static str,
    },
    ExitBadarg,
    RustPanic,
    Badmap,
    Badrecord,
    Badfield,
    PgNotLocal,
    UserRaise,
}

/// Exception reason payload carried in [`BifColdOutcome::Exception`].
pub enum CompatExceptionReason {
    None,
    Raw(RawWord),
    Detached(DetachedTermSlab),
    Badfield {
        module_atom: u32,
        record_atom: u32,
        field_raw: RawWord,
    },
    UserRaise {
        reason_arg: usize,
        top_frame_args_arg: Option<usize>,
        error_info_raw: Option<RawWord>,
        has_arglist: bool,
    },
}

impl fmt::Debug for CompatExceptionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Raw(w) => write!(f, "Raw(0x{:016x})", w.0),
            Self::Detached(slab) => write!(f, "Detached(root=0x{:016x})", slab.root.0),
            Self::Badfield {
                module_atom,
                record_atom,
                field_raw,
            } => f
                .debug_struct("Badfield")
                .field("module_atom", module_atom)
                .field("record_atom", record_atom)
                .field("field_raw", &field_raw.0)
                .finish(),
            Self::UserRaise {
                reason_arg,
                top_frame_args_arg,
                error_info_raw,
                has_arglist,
            } => f
                .debug_struct("UserRaise")
                .field("reason_arg", reason_arg)
                .field("top_frame_args_arg", top_frame_args_arg)
                .field("error_info_raw", &error_info_raw.map(|w| w.0))
                .field("has_arglist", has_arglist)
                .finish(),
        }
    }
}

/// Step result returned by a [`CoreYieldingBif`] slice.
pub enum CoreYieldStep {
    Yielded {
        reductions: u32,
    },
    BudgetExhausted {
        reductions: u32,
    },
    Complete {
        result: RawWord,
        reductions: u32,
    },
    Exception {
        class: ExcClass,
        reason: CompatExceptionReason,
        spec: Option<CompatExceptionSpec>,
        reductions: u32,
    },
    TrapFuture {
        future: Pin<Box<dyn Future<Output = CoreTrapResume> + Send>>,
        reductions: u32,
    },
}

/// Resumable yielding BIF continuation (`143` v1 sites).
pub trait CoreYieldingBif: Send + 'static {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        resources: &mut ColdResourceTable,
        reductions_budget: u32,
    ) -> CoreYieldStep;

    fn trap_arity(&self) -> Option<u32> {
        None
    }
}

/// Resume callback for `CoreTrapResume::Build`.
pub type CoreTrapBuildFn = Box<
    dyn for<'c> FnOnce(&mut BifCtx<'c>, &AtomTable, &mut ColdResourceTable) -> BifRet<'c> + Send,
>;

/// Resume callback for [`CompatMailboxAwait`].
pub type CompatMailboxResume =
    Box<dyn for<'c> FnOnce(&mut BifCtx<'c>, Option<RawWord>) -> BifRet<'c> + Send>;

/// Resume recipe produced by an async `TrapFuture` (`47` v1 sites in `bif-inet`/`bif-file`/`bif-pg`).
pub enum CoreTrapResume {
    Return(RawWord),
    ReturnAtom(&'static str),
    ReturnBytes(Vec<u8>),
    Build(CoreTrapBuildFn),
    Exception {
        class: ExcClass,
        reason: CompatExceptionReason,
        spec: Option<CompatExceptionSpec>,
    },
}

impl fmt::Debug for CoreTrapResume {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Return(w) => write!(f, "Return(0x{:016x})", w.0),
            Self::ReturnAtom(a) => write!(f, "ReturnAtom({a})"),
            Self::ReturnBytes(b) => write!(f, "ReturnBytes(len={})", b.len()),
            Self::Build(_) => f.write_str("Build(<fn>)"),
            Self::Exception { class, spec, .. } => f
                .debug_struct("Exception")
                .field("class", class)
                .field("spec", spec)
                .finish(),
        }
    }
}

/// Selected mailbox-await trap payload.
pub struct CompatMailboxAwait {
    pub target_pid: RawWord,
    pub timeout_ms: Option<u64>,
    pub resume: CompatMailboxResume,
}

impl fmt::Debug for CompatMailboxAwait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompatMailboxAwait")
            .field("target_pid", &self.target_pid.0)
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// Target of a `ProcessBifContext::apply` / `apply_fun` re-entry trap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatApplyTarget {
    Mfa {
        module_atom: u32,
        function_atom: u32,
    },
    Fun(RawWord),
}

/// Resume callback for `ProcessBifContext::apply` / `apply_fun`.
pub type CompatApplyResume = Box<
    dyn for<'c> FnOnce(&mut BifCtx<'c>, Result<RawWord, (ExcClass, RawWord)>) -> BifRet<'c> + Send,
>;

/// Owned trap payload for `ProcessBifContext::apply` / `apply_fun`.
pub struct CompatTrapApply {
    pub target: CompatApplyTarget,
    pub arguments: Vec<RawWord>,
    pub resume: CompatApplyResume,
}

impl fmt::Debug for CompatTrapApply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompatTrapApply")
            .field("target", &self.target)
            .field("arg_count", &self.arguments.len())
            .finish()
    }
}

/// Cold control-transfer payload stored in `CompatCallFrame::cold_outcome` only when
/// `%rax` returns the `((COLD_ERR_CODE as u64) << 8) | 0x7D` (`0x67D`) sentinel.
pub enum BifColdOutcome {
    Exception {
        class: ExcClass,
        reason_detached_or_raw: CompatExceptionReason,
        culprit_idx: Option<u16>,
        spec: Option<CompatExceptionSpec>,
    },
    NotHandled,
    Yield(Box<dyn CoreYieldingBif>),
    TrapFuture(Pin<Box<dyn Future<Output = CoreTrapResume> + Send>>),
    AwaitMailbox(CompatMailboxAwait),
    ExitCallingSelf,
    TrapApply(CompatTrapApply),
}

impl fmt::Debug for BifColdOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exception {
                class,
                reason_detached_or_raw,
                culprit_idx,
                spec,
            } => f
                .debug_struct("Exception")
                .field("class", class)
                .field("reason_detached_or_raw", reason_detached_or_raw)
                .field("culprit_idx", culprit_idx)
                .field("spec", spec)
                .finish(),
            Self::NotHandled => f.write_str("NotHandled"),
            Self::Yield(_) => f.write_str("Yield(<CoreYieldingBif>)"),
            Self::TrapFuture(_) => f.write_str("TrapFuture(<Future>)"),
            Self::AwaitMailbox(await_info) => {
                f.debug_tuple("AwaitMailbox").field(await_info).finish()
            }
            Self::ExitCallingSelf => f.write_str("ExitCallingSelf"),
            Self::TrapApply(apply) => f.debug_tuple("TrapApply").field(apply).finish(),
        }
    }
}

/// Single-register (`8 B` in `%rax`) compatibility BIF outcome `#[repr(transparent)]` over [`BifRet<'call>`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct CompatOutcome<'call>(BifRet<'call>);

const _: () = assert!(core::mem::size_of::<CompatOutcome<'static>>() == 8);

impl<'call> CompatOutcome<'call> {
    #[inline(always)]
    pub const fn cold_bif_ret() -> BifRet<'call> {
        BifRet::ok(BifVal::from_raw_unchecked_call(RawWord(COLD_SENTINEL_RAW)))
    }

    #[inline(always)]
    pub const fn ok(val: BifVal<'call>) -> Self {
        Self(BifRet::ok(val))
    }

    #[inline(always)]
    pub const fn from_bif_ret(ret: BifRet<'call>) -> Self {
        Self(ret)
    }

    #[inline(always)]
    pub const fn from_bif_err(err: BifErr) -> Self {
        Self(BifRet::err(err))
    }

    #[inline(always)]
    pub const fn cold() -> Self {
        Self(Self::cold_bif_ret())
    }

    #[inline(always)]
    pub const fn into_bif_ret(self) -> BifRet<'call> {
        self.0
    }

    #[inline(always)]
    pub const fn is_err(self) -> bool {
        self.0.is_err()
    }

    #[inline(always)]
    pub fn is_cold(self) -> bool {
        self.0 == Self::cold_bif_ret()
    }

    #[inline(always)]
    pub const fn into_result(self) -> Result<BifVal<'call>, BifErr> {
        self.0.into_result()
    }
}

/// Settled outcome after dispatching a v1 `#[bif]` through a [`CompatCallFrame`].
#[derive(Debug)]
pub enum CompatSettled<'call> {
    Value(BifVal<'call>),
    FastErr(BifErr),
    Cold(Box<BifColdOutcome>),
}

// ============================================================================
// Call-Scoped Pin Arena (`OnceLock` Lazy — `0 B` Alloc Unless Needed)
// ============================================================================

struct SmallPinPage {
    slots: Box<[OnceLock<[u8; ON_HEAP_BIN_LIMIT]>], OriginAlloc<Binary>>,
    next: OnceLock<Box<SmallPinPage, OriginAlloc<Binary>>>,
}

impl SmallPinPage {
    fn new() -> Box<Self, OriginAlloc<Binary>> {
        let mut vec: Vec<OnceLock<[u8; ON_HEAP_BIN_LIMIT]>, OriginAlloc<Binary>> =
            Vec::with_capacity_in(SMALL_PIN_PAGE_SLOTS, OriginAlloc::new());
        vec.resize_with(SMALL_PIN_PAGE_SLOTS, OnceLock::new);
        Box::new_in(
            Self {
                slots: vec.into_boxed_slice(),
                next: OnceLock::new(),
            },
            OriginAlloc::new(),
        )
    }
}

struct PinnedRefc(Arc<TrackedBinBox>);

impl PinnedRefc {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        self.0.as_ref().as_ref()
    }
}

struct RefcPinPage {
    slots: [OnceLock<PinnedRefc>; REFC_PIN_PAGE_SLOTS],
    next: OnceLock<Box<RefcPinPage, OriginAlloc<Binary>>>,
}

impl RefcPinPage {
    fn new() -> Box<Self, OriginAlloc<Binary>> {
        Box::new_in(
            Self {
                slots: core::array::from_fn(|_| OnceLock::new()),
                next: OnceLock::new(),
            },
            OriginAlloc::new(),
        )
    }
}

struct CompatPinArena {
    small_head: OnceLock<Box<SmallPinPage, OriginAlloc<Binary>>>,
    small_count: Cell<usize>,
    refc_head: OnceLock<Box<RefcPinPage, OriginAlloc<Binary>>>,
    refc_count: Cell<usize>,
}

impl CompatPinArena {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            small_head: OnceLock::new(),
            small_count: Cell::new(0),
            refc_head: OnceLock::new(),
            refc_count: Cell::new(0),
        }
    }

    fn pin_small(&self, bytes: &[u8]) -> &[u8] {
        if bytes.is_empty() {
            return &[];
        }
        let len = bytes.len().min(ON_HEAP_BIN_LIMIT);
        let idx = self.small_count.get();
        self.small_count.set(idx + 1);
        let page_idx = idx / SMALL_PIN_PAGE_SLOTS;
        let slot_idx = idx % SMALL_PIN_PAGE_SLOTS;

        let mut page = self.small_head.get_or_init(SmallPinPage::new).as_ref();
        for _ in 0..page_idx {
            page = page.next.get_or_init(SmallPinPage::new).as_ref();
        }
        let mut arr = [0u8; ON_HEAP_BIN_LIMIT];
        if let (Some(dst), Some(src)) = (arr.get_mut(..len), bytes.get(..len)) {
            for (d, s) in dst.iter_mut().zip(src.iter()) {
                *d = *s;
            }
        }
        let Some(slot) = page.slots.get(slot_idx) else {
            return &[];
        };
        let stored = slot.get_or_init(|| arr);
        stored.get(..len).unwrap_or(&[])
    }

    fn pin_refc(&self, entry: PinnedRefc) -> &[u8] {
        let idx = self.refc_count.get();
        self.refc_count.set(idx + 1);
        let page_idx = idx / REFC_PIN_PAGE_SLOTS;
        let slot_idx = idx % REFC_PIN_PAGE_SLOTS;

        let mut page = self.refc_head.get_or_init(RefcPinPage::new).as_ref();
        for _ in 0..page_idx {
            page = page.next.get_or_init(RefcPinPage::new).as_ref();
        }
        let Some(slot) = page.slots.get(slot_idx) else {
            return &[];
        };
        let stored = slot.get_or_init(|| entry);
        stored.as_slice()
    }
}

// ============================================================================
// `CompatCallFrame<'call>`
// ============================================================================

struct CompatFrameState<'call> {
    heap: HeapMut<'call>,
    atoms: &'call AtomTable,
    resources: ResourceTableRef<'call>,
    self_pid: Option<RawWord>,
    extra_reductions: u32,
    reductions_budget: u32,
    cold_outcome: Option<Box<BifColdOutcome>>,
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
}

/// Stack-allocated call frame backing [`CompatNativeCall`], [`CompatBifArgs`], and [`CompatTermRef`].
///
/// Holds `cold_outcome: Option<Box<BifColdOutcome>>` (`0 B` heap allocation on the 99.9%
/// value and fast-error paths) and a lazy `OnceLock<CompatPinArena>` (`0 B` unless `as_aligned_bytes`
/// pins a binary slice).
pub struct CompatCallFrame<'call> {
    state: RefCell<CompatFrameState<'call>>,
    pins: OnceLock<CompatPinArena>,
}

impl<'call> CompatCallFrame<'call> {
    /// Creates a frame over a `HeapMut<'call>`.
    #[inline(always)]
    pub fn new(
        heap: HeapMut<'call>,
        atoms: &'call AtomTable,
        resources: ResourceTableRef<'call>,
        self_pid: Option<RawWord>,
        reductions_budget: u32,
    ) -> Self {
        Self {
            state: RefCell::new(CompatFrameState {
                heap,
                atoms,
                resources,
                self_pid,
                extra_reductions: 0,
                reductions_budget,
                cold_outcome: None,
                _brand: PhantomData,
            }),
            pins: OnceLock::new(),
        }
    }

    #[inline(always)]
    pub fn take_cold_outcome(&self) -> Option<Box<BifColdOutcome>> {
        self.state.borrow_mut().cold_outcome.take()
    }

    #[inline(always)]
    pub fn set_cold_outcome(&self, outcome: BifColdOutcome) -> CompatOutcome<'call> {
        cold_path();
        self.state.borrow_mut().cold_outcome = Some(Box::new(outcome));
        CompatOutcome::cold()
    }

    #[inline(always)]
    pub fn take_extra_reductions(&self) -> u32 {
        core::mem::take(&mut self.state.borrow_mut().extra_reductions)
    }

    /// Settles a [`CompatOutcome`] into [`CompatSettled`] (zero-alloc on value & fast error).
    #[inline]
    pub fn settle(&self, outcome: CompatOutcome<'call>) -> CompatSettled<'call> {
        if outcome.is_cold() {
            cold_path();
            if let Some(cold) = self.take_cold_outcome() {
                return CompatSettled::Cold(cold);
            }
            return CompatSettled::FastErr(BifErr::BadArg);
        }
        match outcome.into_result() {
            Ok(val) => CompatSettled::Value(val),
            Err(err) => CompatSettled::FastErr(err),
        }
    }

    #[inline(always)]
    pub const fn term_ref(&'call self, val: BifVal<'call>) -> CompatTermRef<'call> {
        CompatTermRef {
            frame: self,
            raw: val.raw(),
        }
    }

    #[inline(always)]
    fn pin_arena(&self) -> &CompatPinArena {
        self.pins.get_or_init(CompatPinArena::new)
    }
}

// ============================================================================
// `CompatBifArgs<'call>` & `16 B Copy` `CompatTermRef<'call>`
// ============================================================================

/// Zero-alloc `Copy` projection over `&'call [BifVal<'call>]` + `&'call CompatCallFrame<'call>`.
#[derive(Clone, Copy)]
pub struct CompatBifArgs<'call> {
    frame: &'call CompatCallFrame<'call>,
    args: &'call [BifVal<'call>],
}

impl<'call> CompatBifArgs<'call> {
    #[inline(always)]
    pub const fn new(frame: &'call CompatCallFrame<'call>, args: &'call [BifVal<'call>]) -> Self {
        Self { frame, args }
    }

    #[inline(always)]
    pub const fn len(self) -> usize {
        self.args.len()
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.args.is_empty()
    }

    #[inline(always)]
    pub fn raw_arg(self, index: usize) -> Option<BifVal<'call>> {
        self.args.get(index).copied()
    }

    #[inline(always)]
    pub fn get(self, index: usize) -> Option<CompatTermRef<'call>> {
        self.args.get(index).map(|&v| CompatTermRef {
            frame: self.frame,
            raw: v.raw(),
        })
    }

    #[inline(always)]
    pub fn with_term_ref<R>(
        self,
        index: usize,
        read: impl FnOnce(CompatTermRef<'call>) -> R,
    ) -> Result<R, CompatArgErr> {
        let Some(&val) = self.args.get(index) else {
            return Err(CompatArgErr::OutOfRange);
        };
        Ok(read(CompatTermRef {
            frame: self.frame,
            raw: val.raw(),
        }))
    }

    #[inline(always)]
    pub fn with_term_ref_pair<R>(
        self,
        left: usize,
        right: usize,
        read: impl FnOnce(CompatTermRef<'call>, CompatTermRef<'call>) -> R,
    ) -> Result<R, CompatArgErr> {
        let Some(&lv) = self.args.get(left) else {
            return Err(CompatArgErr::OutOfRange);
        };
        let Some(&rv) = self.args.get(right) else {
            return Err(CompatArgErr::OutOfRange);
        };
        Ok(read(
            CompatTermRef {
                frame: self.frame,
                raw: lv.raw(),
            },
            CompatTermRef {
                frame: self.frame,
                raw: rv.raw(),
            },
        ))
    }

    /// Bounded structural length for the dynamic BIF cost DSL.
    pub fn structural_len(self, index: usize) -> Result<u32, CompatArgErr> {
        let term = self.get(index).ok_or(CompatArgErr::OutOfRange)?;
        if term.is_nil() {
            return Ok(0);
        }
        if let Some(len) = term.tuple_len() {
            return Ok(len as u32);
        }
        if let Some(len) = term.map_len() {
            return Ok(len as u32);
        }
        if let Some(bits) = term.bit_size() {
            return Ok(bits.div_ceil(8).min(u32::MAX as u64) as u32);
        }
        if is_cons_word(term.raw) {
            let st = self.frame.state.borrow();
            let mut cur = term.raw;
            let mut n = 0u32;
            while is_cons_word(cur) && n < 16_384 {
                let Some(pair) = st.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                    break;
                };
                n += 1;
                cur = pair[1];
            }
            return Ok(n);
        }
        Ok(1)
    }
}

/// Owned numeric projection returned by [`CompatTermRef::as_number`].
#[derive(Clone, Debug, PartialEq)]
pub enum CompatNumber {
    Small(i64),
    BigInt { negative: bool, limbs: Vec<u64> },
    Float(f64),
}

/// Sign-magnitude classification matching `RegionSetIntegerSignMagnitude`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatIntegerSignMagnitude {
    Nonnegative(u64),
    Negative(u64),
    PositiveOverflow,
    NegativeOverflow,
    Float,
    NotInteger,
}

/// One element emitted by [`CompatTermRef::visit_list`].
#[derive(Clone, Copy)]
pub enum CompatListItem<'call> {
    Element(CompatTermRef<'call>),
    ImproperTail(CompatTermRef<'call>),
}

/// `16 B Copy` zero-allocation term handle over `(&'call CompatCallFrame<'call>, RawWord)`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CompatTermRef<'call> {
    frame: &'call CompatCallFrame<'call>,
    raw: RawWord,
}

const _: () = assert!(core::mem::size_of::<CompatTermRef<'static>>() == 16);

impl fmt::Debug for CompatTermRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CompatTermRef(0x{:016x})", self.raw.0)
    }
}

impl<'call> CompatTermRef<'call> {
    #[inline(always)]
    pub const fn raw(self) -> RawWord {
        self.raw
    }

    #[inline(always)]
    pub const fn bif_val(self) -> BifVal<'call> {
        BifVal::from_raw_unchecked_call(self.raw)
    }

    #[inline(always)]
    pub fn same_tagged_word(self, other: Self) -> bool {
        core::ptr::eq(self.frame, other.frame) && self.raw == other.raw
    }

    #[inline(always)]
    pub const fn is_nil(self) -> bool {
        self.raw.is_nil()
    }

    #[inline(always)]
    pub const fn as_bool(self) -> Option<bool> {
        match self.raw.as_atom() {
            Some(ATOM_TRUE) => Some(true),
            Some(ATOM_FALSE) => Some(false),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_atom_id(self) -> Option<u32> {
        self.raw.as_atom()
    }

    #[inline(always)]
    pub const fn is_atom(self) -> bool {
        self.raw.is_atom()
    }

    #[inline]
    pub fn as_atom_str(self) -> Option<String> {
        let id = self.raw.as_atom()?;
        self.frame.state.borrow().atoms.resolve(id)
    }

    #[inline]
    pub fn is_atom_str(self, expected: &str) -> bool {
        let Some(id) = self.raw.as_atom() else {
            return false;
        };
        self.frame
            .state
            .borrow()
            .atoms
            .with_read_slice(|slice| slice.get(id as usize).is_some_and(|s| s == expected))
    }

    // --- Numbers ---

    #[inline(always)]
    pub fn as_i64(self) -> Option<i64> {
        if let Some(v) = self.raw.as_small() {
            return Some(v);
        }
        self.as_i64_bigint_slow()
    }

    #[cold]
    #[inline(never)]
    fn as_i64_bigint_slow(self) -> Option<i64> {
        cold_path();
        let st = self.frame.state.borrow();
        to_i64_in_heap(&st.heap, self.raw)
    }

    #[inline(always)]
    pub fn as_isize(self) -> Option<isize> {
        self.as_i64().and_then(|v| isize::try_from(v).ok())
    }

    #[inline]
    pub fn as_u64(self) -> Option<u64> {
        if let Some(v) = self.raw.as_small() {
            return u64::try_from(v).ok();
        }
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT
            || RawWord::big_int_is_negative(hdr)
            || RawWord::header_payload(hdr) != 1
        {
            return None;
        }
        tail.get(1).map(|w| w.0)
    }

    #[inline]
    pub fn as_integer_sign_magnitude(self) -> Option<(bool, Vec<u64>)> {
        if let Some(v) = self.raw.as_small() {
            if v == 0 {
                return Some((false, Vec::new()));
            }
            return Some((v < 0, vec![v.unsigned_abs()]));
        }
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return None;
        }
        let len = RawWord::header_payload(hdr);
        if len == 0 {
            return None;
        }
        let limbs_slice = tail.get(1..1 + len)?;
        if limbs_slice.last().is_none_or(|w| w.0 == 0) {
            return None;
        }
        let limbs: Vec<u64> = limbs_slice.iter().map(|w| w.0).collect();
        Some((RawWord::big_int_is_negative(hdr), limbs))
    }

    #[inline]
    pub fn integer_sign_magnitude(self) -> CompatIntegerSignMagnitude {
        if let Some(v) = self.raw.as_small() {
            return if v < 0 {
                CompatIntegerSignMagnitude::Negative(v.unsigned_abs())
            } else {
                CompatIntegerSignMagnitude::Nonnegative(v as u64)
            };
        }
        let st = self.frame.state.borrow();
        let Some(tail) = st.heap.object_tail(self.raw, TAG_BOXED) else {
            return CompatIntegerSignMagnitude::NotInteger;
        };
        let Some(&hdr_w) = tail.first() else {
            return CompatIntegerSignMagnitude::NotInteger;
        };
        let hdr = hdr_w.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLOAT => CompatIntegerSignMagnitude::Float,
            HDR_BIG_INT => {
                let len = RawWord::header_payload(hdr);
                if len == 0 {
                    return CompatIntegerSignMagnitude::NotInteger;
                }
                let Some(limbs) = tail.get(1..1 + len) else {
                    return CompatIntegerSignMagnitude::NotInteger;
                };
                let neg = RawWord::big_int_is_negative(hdr);
                if len == 1
                    && let Some(&w0) = limbs.first()
                {
                    if neg {
                        CompatIntegerSignMagnitude::Negative(w0.0)
                    } else {
                        CompatIntegerSignMagnitude::Nonnegative(w0.0)
                    }
                } else if neg {
                    CompatIntegerSignMagnitude::NegativeOverflow
                } else {
                    CompatIntegerSignMagnitude::PositiveOverflow
                }
            }
            _ => CompatIntegerSignMagnitude::NotInteger,
        }
    }

    #[inline]
    pub fn as_f64(self) -> Option<f64> {
        if is_immediate_word(self.raw) || is_cons_word(self.raw) || is_tuple_word(self.raw) {
            return None;
        }
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_FLOAT {
            return None;
        }
        let val = f64::from_bits(tail.get(1)?.0);
        val.is_finite().then_some(val)
    }

    /// Projects any BEAM number (`Small`, `HDR_BIG_INT`, or `HDR_FLOAT`) into `f64`.
    #[inline]
    pub fn as_number_f64(self) -> Option<f64> {
        if let Some(f) = self.as_f64() {
            return Some(f);
        }
        let st = self.frame.state.borrow();
        bigint_to_f64_in_heap(&st.heap, self.raw).ok().flatten()
    }

    #[inline]
    pub fn as_number(self) -> Option<CompatNumber> {
        if let Some(v) = self.raw.as_small() {
            return Some(CompatNumber::Small(v));
        }
        if let Some(f) = self.as_f64() {
            return Some(CompatNumber::Float(f));
        }
        self.as_integer_sign_magnitude()
            .map(|(negative, limbs)| CompatNumber::BigInt { negative, limbs })
    }

    // --- Type Predicates (`TAG_OVERFLOW`-safe) ---

    #[inline(always)]
    pub fn is_integer(self) -> bool {
        if self.raw.as_small().is_some() {
            return true;
        }
        let st = self.frame.state.borrow();
        is_integer_in_heap(&st.heap, self.raw)
    }

    #[inline(always)]
    pub fn is_float(self) -> bool {
        self.boxed_subtag() == Some(HDR_FLOAT)
    }

    #[inline(always)]
    pub fn is_number(self) -> bool {
        self.is_integer() || self.is_float()
    }

    #[inline(always)]
    pub fn is_binary(self) -> bool {
        let st = self.frame.state.borrow();
        let Some(tail) = st.heap.object_tail(self.raw, TAG_BOXED) else {
            return false;
        };
        let Some(&hdr_w) = tail.first() else {
            return false;
        };
        let hdr = hdr_w.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => true,
            HDR_SUB_BIN => RawWord::sub_bin_rem_bits(hdr).0 == 0,
            _ => false,
        }
    }

    #[inline(always)]
    pub fn is_bitstring(self) -> bool {
        matches!(
            self.boxed_subtag(),
            Some(HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN)
        )
    }

    #[inline(always)]
    pub const fn is_list(self) -> bool {
        self.raw.is_nil() || is_cons_word(self.raw)
    }

    #[inline(always)]
    pub const fn is_nonempty_list(self) -> bool {
        is_cons_word(self.raw)
    }

    #[inline(always)]
    pub const fn is_tuple(self) -> bool {
        self.raw.0 == EMPTY_TUPLE_RAW || is_tuple_word(self.raw)
    }

    #[inline(always)]
    pub fn is_map(self) -> bool {
        matches!(self.boxed_subtag(), Some(HDR_FLATMAP | HDR_HAMT_NODE))
    }

    #[inline(always)]
    pub fn is_fun(self) -> bool {
        self.boxed_subtag() == Some(HDR_CLOSURE)
    }

    #[inline(always)]
    pub fn is_pid(self) -> bool {
        if (self.raw.0 & IMM_BYTE_MASK) == IMM_PID_TAG {
            return true;
        }
        self.external_id_kind() == Some(0)
    }

    #[inline(always)]
    pub fn is_port(self) -> bool {
        if (self.raw.0 & IMM_BYTE_MASK) == IMM_PORT_TAG {
            return true;
        }
        self.external_id_kind() == Some(1)
    }

    #[inline(always)]
    pub fn is_ref(self) -> bool {
        match self.boxed_subtag() {
            Some(HDR_LOCAL_REF | HDR_COLD_HANDLE) => true,
            Some(HDR_EXTERNAL_ID) => self.external_id_kind() == Some(2),
            _ => false,
        }
    }

    #[inline(always)]
    fn boxed_subtag(self) -> Option<u64> {
        if is_immediate_word(self.raw) || is_cons_word(self.raw) || is_tuple_word(self.raw) {
            return None;
        }
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        Some(hdr & HDR_SUBTAG_MASK)
    }

    #[inline(always)]
    fn external_id_kind(self) -> Option<u64> {
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) == HDR_EXTERNAL_ID {
            Some((hdr >> 7) & 0b11)
        } else {
            None
        }
    }

    // --- Tuples & Lists ---

    #[inline]
    pub fn tuple_len(self) -> Option<usize> {
        if self.raw.0 == EMPTY_TUPLE_RAW {
            return Some(0);
        }
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_TUPLE)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        Some(RawWord::header_payload(hdr))
    }

    #[inline]
    pub fn tuple_element(self, index_0based: usize) -> Option<CompatTermRef<'call>> {
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_TUPLE)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if index_0based >= arity {
            return None;
        }
        let elem = *tail.get(1 + index_0based)?;
        Some(CompatTermRef {
            frame: self.frame,
            raw: elem,
        })
    }

    #[inline]
    pub fn list_head_tail(self) -> Option<(CompatTermRef<'call>, CompatTermRef<'call>)> {
        let st = self.frame.state.borrow();
        let pair = st.heap.object_tail(self.raw, TAG_CONS)?.get(..2)?;
        let &[h, t] = pair else {
            return None;
        };
        Some((
            CompatTermRef {
                frame: self.frame,
                raw: h,
            },
            CompatTermRef {
                frame: self.frame,
                raw: t,
            },
        ))
    }

    /// Iteratively folds a proper list (`0` stack recursion on `5,000+` elements).
    ///
    /// Returns `Ok(None)` if `self` is not a proper list (improper tail or non-list),
    /// `Ok(Some(acc))` for proper lists (including `[]`), or `Err(e)` if `f` errors.
    /// Does NOT hold a borrow on `CompatCallFrame` across `f` invocations.
    pub fn try_fold_list<Acc, E>(
        self,
        mut acc: Acc,
        mut f: impl FnMut(Acc, CompatTermRef<'call>) -> Result<Acc, E>,
    ) -> Result<Option<Acc>, E> {
        let mut cur = self.raw;
        loop {
            if cur.is_nil() {
                return Ok(Some(acc));
            }
            if !is_cons_word(cur) {
                return Ok(None);
            }
            let next_pair = {
                let st = self.frame.state.borrow();
                st.heap
                    .object_tail(cur, TAG_CONS)
                    .and_then(|s| s.get(..2))
                    .and_then(|pair| {
                        let &[h, t] = pair else { return None };
                        Some((h, t))
                    })
            };
            let Some((head, tail)) = next_pair else {
                return Ok(None);
            };
            acc = f(
                acc,
                CompatTermRef {
                    frame: self.frame,
                    raw: head,
                },
            )?;
            cur = tail;
        }
    }

    /// Iterative bounded list visitor supporting improper tails (`0` stack recursion).
    pub fn visit_list(
        self,
        element_limit: usize,
        mut visit: impl FnMut(CompatListItem<'call>) -> bool,
    ) -> usize {
        let mut cur = self.raw;
        let mut count = 0usize;
        while is_cons_word(cur) && count < element_limit {
            let next_pair = {
                let st = self.frame.state.borrow();
                st.heap
                    .object_tail(cur, TAG_CONS)
                    .and_then(|s| s.get(..2))
                    .and_then(|pair| {
                        let &[h, t] = pair else { return None };
                        Some((h, t))
                    })
            };
            let Some((head, tail)) = next_pair else {
                return count;
            };
            count += 1;
            let keep_going = visit(CompatListItem::Element(CompatTermRef {
                frame: self.frame,
                raw: head,
            }));
            cur = tail;
            if !keep_going {
                return count;
            }
        }
        if !cur.is_nil() && !is_cons_word(cur) {
            let _ = visit(CompatListItem::ImproperTail(CompatTermRef {
                frame: self.frame,
                raw: cur,
            }));
        }
        count
    }

    // --- Binaries & Bitstrings ---

    /// Returns total bit length of a `HeapBin`, `RefcBin`, or `SubBin`.
    pub fn bit_size(self) -> Option<u64> {
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => (RawWord::header_payload(hdr) as u64).checked_mul(8),
            HDR_SUB_BIN => {
                let bytes = tail.get(3)?.0;
                let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr);
                bytes.checked_mul(8)?.checked_add(bit_len_rem as u64)
            }
            _ => None,
        }
    }

    /// Returns OTP `byte_size/1` (rounds up partial trailing bits).
    pub fn byte_size(self) -> Option<u64> {
        self.bit_size().map(|b| b.div_ceil(8))
    }

    /// Returns OTP `binary:referenced_byte_size/1` for a binary or bitstring.
    pub fn referenced_byte_size(self) -> Option<u64> {
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => Some(RawWord::header_payload(hdr) as u64),
            HDR_SUB_BIN => {
                let orig = *tail.get(1)?;
                let orig_tail = st.heap.object_tail(orig, TAG_BOXED)?;
                let orig_hdr = orig_tail.first()?.0;
                match orig_hdr & HDR_SUBTAG_MASK {
                    HDR_HEAP_BIN | HDR_REFC_BIN => Some(RawWord::header_payload(orig_hdr) as u64),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Borrows or unpacks byte-aligned binary bytes (`None` for non-byte-multiple bitstrings).
    /// `RefcBin` and aligned `SubBin` over `RefcBin` borrow `&'call [u8]` with **0 byte copies**.
    pub fn as_aligned_bytes(self) -> Option<Cow<'call, [u8]>> {
        enum Extracted {
            PinnedSmall([u8; ON_HEAP_BIN_LIMIT], usize),
            BorrowedArc(Arc<TrackedBinBox>, usize, usize),
            Owned(Vec<u8>),
        }

        let extracted = {
            let mut st = self.frame.state.borrow_mut();
            let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
            let hdr = tail.first()?.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_HEAP_BIN => {
                    let len = RawWord::header_payload(hdr);
                    let words = tail.get(1..1 + len.div_ceil(8))?;
                    if len <= ON_HEAP_BIN_LIMIT {
                        let buf = unpack_heap_bin_inline(words, 0, len)?;
                        Extracted::PinnedSmall(buf, len)
                    } else {
                        Extracted::Owned(unpack_heap_bin_words(words, 0, len)?)
                    }
                }
                HDR_REFC_BIN => {
                    let len = RawWord::header_payload(hdr);
                    let bin_id = tail.get(1)?.0 as u32;
                    let arc = freeze_or_clone_refc(st.heap.bins, bin_id, len)?;
                    Extracted::BorrowedArc(arc, 0, len)
                }
                HDR_SUB_BIN => {
                    let sub = tail.get(..4)?;
                    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                    if bit_len_rem != 0 {
                        return None;
                    }
                    let orig = sub[1];
                    let byte_off = sub[2].0 as usize;
                    let byte_len = sub[3].0 as usize;
                    if bit_off_rem == 0 {
                        let orig_tail = st.heap.object_tail(orig, TAG_BOXED)?;
                        let orig_hdr = orig_tail.first()?.0;
                        match orig_hdr & HDR_SUBTAG_MASK {
                            HDR_REFC_BIN => {
                                let total = RawWord::header_payload(orig_hdr);
                                let end = byte_off.checked_add(byte_len)?;
                                if end > total {
                                    return None;
                                }
                                let bin_id = orig_tail.get(1)?.0 as u32;
                                let arc = freeze_or_clone_refc(st.heap.bins, bin_id, total)?;
                                Extracted::BorrowedArc(arc, byte_off, end)
                            }
                            HDR_HEAP_BIN => {
                                let total = RawWord::header_payload(orig_hdr);
                                let end = byte_off.checked_add(byte_len)?;
                                if end > total {
                                    return None;
                                }
                                let words = orig_tail.get(1..1 + total.div_ceil(8))?;
                                if byte_len <= ON_HEAP_BIN_LIMIT {
                                    let buf = unpack_heap_bin_inline(words, byte_off, byte_len)?;
                                    Extracted::PinnedSmall(buf, byte_len)
                                } else {
                                    Extracted::Owned(unpack_heap_bin_words(
                                        words, byte_off, byte_len,
                                    )?)
                                }
                            }
                            _ => return None,
                        }
                    } else {
                        let out = extract_unaligned_whole_bytes(
                            &st.heap,
                            orig,
                            byte_off,
                            bit_off_rem,
                            byte_len,
                        )?;
                        Extracted::Owned(out)
                    }
                }
                _ => return None,
            }
        };

        match extracted {
            Extracted::PinnedSmall(buf, len) => {
                let pinned = self.frame.pin_arena().pin_small(buf.get(..len)?);
                Some(Cow::Borrowed(pinned))
            }
            Extracted::BorrowedArc(arc, start, end) => {
                let pinned = self.frame.pin_arena().pin_refc(PinnedRefc(arc));
                Some(Cow::Borrowed(pinned.get(start..end)?))
            }
            Extracted::Owned(v) => Some(Cow::Owned(v)),
        }
    }

    /// Copies a whole-byte bitstring (including unaligned bit offsets) into aligned `Vec<u8>`.
    pub fn copy_aligned_bitstring_bytes(self) -> Option<Vec<u8>> {
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let len = RawWord::header_payload(hdr);
                let words = tail.get(1..1 + len.div_ceil(8))?;
                unpack_heap_bin_words(words, 0, len)
            }
            HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = tail.get(1)?.0 as u32;
                Some(st.heap.bins.get_slice(bin_id, len)?.to_vec())
            }
            HDR_SUB_BIN => {
                let sub = tail.get(..4)?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem != 0 {
                    return None;
                }
                let orig = sub[1];
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                if bit_off_rem == 0 {
                    let orig_tail = st.heap.object_tail(orig, TAG_BOXED)?;
                    let orig_hdr = orig_tail.first()?.0;
                    match orig_hdr & HDR_SUBTAG_MASK {
                        HDR_REFC_BIN => {
                            let total = RawWord::header_payload(orig_hdr);
                            let end = byte_off.checked_add(byte_len)?;
                            if end > total {
                                return None;
                            }
                            let bin_id = orig_tail.get(1)?.0 as u32;
                            Some(
                                st.heap
                                    .bins
                                    .get_slice(bin_id, total)?
                                    .get(byte_off..end)?
                                    .to_vec(),
                            )
                        }
                        HDR_HEAP_BIN => {
                            let total = RawWord::header_payload(orig_hdr);
                            let end = byte_off.checked_add(byte_len)?;
                            if end > total {
                                return None;
                            }
                            let words = orig_tail.get(1..1 + total.div_ceil(8))?;
                            unpack_heap_bin_words(words, byte_off, byte_len)
                        }
                        _ => None,
                    }
                } else {
                    extract_unaligned_whole_bytes(&st.heap, orig, byte_off, bit_off_rem, byte_len)
                }
            }
            _ => None,
        }
    }

    // --- Maps (`FlatMap` + Content-Hashed `HAMT`) ---

    pub fn map_len(self) -> Option<usize> {
        let st = self.frame.state.borrow();
        let tail = st.heap.object_tail(self.raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLATMAP => Some(RawWord::header_payload(hdr)),
            HDR_HAMT_NODE => {
                let mut count = 0usize;
                let mut stack = vec![self.raw];
                while let Some(node) = stack.pop() {
                    let nt = st.heap.object_tail(node, TAG_BOXED)?;
                    let nhdr = nt.first()?.0;
                    if (nhdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
                        return None;
                    }
                    let len = RawWord::hamt_child_len(nhdr);
                    let children = nt.get(1..1 + len)?;
                    for &c in children {
                        if is_cons_word(c) {
                            count += 1;
                        } else {
                            stack.push(c);
                        }
                    }
                }
                Some(count)
            }
            _ => None,
        }
    }

    /// Looks up `key` in a `FlatMap` or content-hashed `HAMT` using `beam_eq_exact_in_heap`.
    ///
    /// Returns `None` if `self` is NOT a map (`badmap`), `Some(None)` if `key` is absent,
    /// or `Some(Some(val))` if present.
    pub fn try_map_get(self, key: CompatTermRef<'call>) -> Option<Option<CompatTermRef<'call>>> {
        let st = self.frame.state.borrow();
        let val_opt = map_lookup_in_heap(&st.heap, st.atoms, self.raw, key.raw)?;
        Some(val_opt.map(|raw| CompatTermRef {
            frame: self.frame,
            raw,
        }))
    }

    /// Iteratively visits all `(key, val)` pairs of a `FlatMap` or `HAMT`.
    ///
    /// Returns `Ok(None)` if `self` is not a map. Drops the frame borrow before invoking `f`.
    pub fn try_for_each_map_entry<E>(
        self,
        mut f: impl FnMut(CompatTermRef<'call>, CompatTermRef<'call>) -> Result<bool, E>,
    ) -> Result<Option<usize>, E> {
        let pairs_opt = {
            let st = self.frame.state.borrow();
            collect_map_pairs_in_heap(&st.heap, self.raw)
        };
        let Some(pairs) = pairs_opt else {
            return Ok(None);
        };
        let mut visited = 0usize;
        for (k, v) in pairs {
            visited += 1;
            let cont = f(
                CompatTermRef {
                    frame: self.frame,
                    raw: k,
                },
                CompatTermRef {
                    frame: self.frame,
                    raw: v,
                },
            )?;
            if !cont {
                break;
            }
        }
        Ok(Some(visited))
    }

    // --- Resources & MagicRefs (`ColdResourceTable`) ---

    pub fn get_resource<T: Any + Send + Sync + 'static>(self) -> Option<ResourceArc<T>> {
        let st = self.frame.state.borrow();
        let id = read_cold_handle_in_heap(&st.heap, self.raw)?;
        if id.kind != ColdKind::Resource {
            return None;
        }
        match &st.resources {
            ResourceTableRef::None => None,
            ResourceTableRef::Borrowed(tbl) => {
                tbl.get_resource_arc::<T>(id.slot_idx, id.generation)
            }
            ResourceTableRef::BorrowedMut(tbl) => {
                tbl.get_resource_arc::<T>(id.slot_idx, id.generation)
            }
            ResourceTableRef::Shared(tbl) => tbl.get_resource_arc::<T>(id.slot_idx, id.generation),
        }
    }

    pub fn with_resource<T: Any + Send + Sync + 'static, R>(
        self,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let arc = self.get_resource::<T>()?;
        Some(f(&*arc))
    }

    pub fn get_magic(self) -> Option<MagicRefPayload> {
        let st = self.frame.state.borrow();
        let id = read_cold_handle_in_heap(&st.heap, self.raw)?;
        if id.kind != ColdKind::MagicRef {
            return None;
        }
        match &st.resources {
            ResourceTableRef::Borrowed(tbl) => {
                tbl.get_magic_ref(id.slot_idx, id.generation).cloned()
            }
            ResourceTableRef::BorrowedMut(tbl) => {
                tbl.get_magic_ref(id.slot_idx, id.generation).cloned()
            }
            ResourceTableRef::None | ResourceTableRef::Shared(_) => None,
        }
    }

    // --- Comparison & Hashing (OTP 29 Parity + `TAG_OVERFLOW`) ---

    #[inline]
    pub fn erl_cmp(self, other: CompatTermRef<'call>) -> Ordering {
        let st = self.frame.state.borrow();
        if core::ptr::eq(self.frame, other.frame) {
            beam_cmp_in_heap_with_atom_table(&st.heap, Some(st.atoms), self.raw, other.raw, false)
        } else {
            // Cross-frame fallback: compare materialized/detached? Fallback to exact same-frame fast path.
            let other_st = other.frame.state.borrow();
            let _ = other_st;
            beam_cmp_in_heap_with_atom_table(&st.heap, Some(st.atoms), self.raw, other.raw, false)
        }
    }

    #[inline]
    pub fn erl_cmp_exact(self, other: CompatTermRef<'call>) -> Ordering {
        let st = self.frame.state.borrow();
        beam_cmp_in_heap_with_atom_table(&st.heap, Some(st.atoms), self.raw, other.raw, true)
    }

    #[inline]
    pub fn erl_eq_exact(self, other: CompatTermRef<'call>) -> bool {
        if !core::ptr::eq(self.frame, other.frame) {
            return false;
        }
        let st = self.frame.state.borrow();
        beam_eq_exact_in_heap(&st.heap, self.raw, other.raw)
    }

    #[inline]
    pub fn erl_eq_arith(self, other: CompatTermRef<'call>) -> bool {
        if !core::ptr::eq(self.frame, other.frame) {
            return false;
        }
        let st = self.frame.state.borrow();
        beam_eq_arith_in_heap(&st.heap, self.raw, other.raw)
    }

    #[inline]
    pub fn phash2(self) -> Option<u32> {
        self.phash2_with_range(1u32 << 27)
    }

    pub fn phash2_with_range(self, range: u32) -> Option<u32> {
        if range == 0 {
            return None;
        }
        let st = self.frame.state.borrow();
        let res = st.atoms.with_read_slice(|atom_slice| {
            let src = CompatHashSource {
                heap: &st.heap,
                atoms: atom_slice,
                root: self.raw,
            };
            make_hash2(&src)
        });
        res.ok().map(|o| ((o.hash as u64) % (range as u64)) as u32)
    }
}

// ============================================================================
// `CompatNativeCall<'call>`, `CompatNativeBuild<'borrow, 'call>`, & `CompatBuilt<'call>`
// ============================================================================

/// Zero-alloc `8 B Copy` handle to a term already materialized directly in `Young` / `OverflowScratch`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct CompatBuilt<'call>(BifVal<'call>);

const _: () = assert!(core::mem::size_of::<CompatBuilt<'static>>() == 8);

impl<'call> CompatBuilt<'call> {
    #[inline(always)]
    pub const fn raw(self) -> RawWord {
        self.0.raw()
    }

    #[inline(always)]
    pub const fn bif_val(self) -> BifVal<'call> {
        self.0
    }

    #[inline(always)]
    pub const fn from_bif_val(val: BifVal<'call>) -> Self {
        Self(val)
    }
}

/// Direct heap builder allocating straight into `BifCtx<'call>` (`SPACE_YOUNG` + `OverflowScratch`).
pub struct CompatNativeBuild<'borrow, 'call> {
    frame: &'borrow CompatCallFrame<'call>,
}

impl<'call> CompatNativeBuild<'_, 'call> {
    #[inline(always)]
    pub const fn nil(&mut self) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        Ok(CompatBuilt(BifVal::nil()))
    }

    #[inline(always)]
    pub const fn bool(&mut self, value: bool) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        Ok(CompatBuilt(BifVal::atom(if value {
            ATOM_TRUE
        } else {
            ATOM_FALSE
        })))
    }

    #[inline(always)]
    pub const fn atom(&mut self, atom_id: u32) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        Ok(CompatBuilt(BifVal::atom(atom_id)))
    }

    #[inline]
    pub fn atom_str(&mut self, name: &str) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if name.chars().count() > MAX_ATOM_CHARS {
            return Err(CompatBuildErr::SystemLimit);
        }
        let id = self.frame.state.borrow().atoms.intern(name);
        Ok(CompatBuilt(BifVal::atom(id)))
    }

    #[inline(always)]
    pub fn i64(&mut self, value: i64) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if (SMALL_MIN..=SMALL_MAX).contains(&value) {
            return Ok(CompatBuilt(BifVal::small(value)));
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = from_i64(&mut st.heap, value);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    #[inline(always)]
    pub fn u64(&mut self, value: u64) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if value <= SMALL_MAX as u64 {
            return Ok(CompatBuilt(BifVal::small(value as i64)));
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = from_u64(&mut st.heap, value);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn bigint_from_limbs(
        &mut self,
        is_negative: bool,
        limbs: &[u64],
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if limbs.len() > MAX_COMPAT_BIGINT_LIMBS {
            return Err(CompatBuildErr::SystemLimit);
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = from_sign_and_limbs(&mut st.heap, is_negative, limbs);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    #[inline]
    pub fn f64(&mut self, value: f64) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if !value.is_finite() {
            return Err(CompatBuildErr::BadArg);
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = st.heap.alloc_float(value);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    #[inline(always)]
    pub const fn pid(
        &mut self,
        local_id: u32,
        generation: u16,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        Ok(CompatBuilt(BifVal::pid(local_id, generation)))
    }

    #[inline(always)]
    pub const fn port(
        &mut self,
        local_id: u32,
        generation: u16,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(RawWord::port(
            local_id, generation,
        ))))
    }

    #[inline]
    pub fn local_ref(&mut self, ref_id: u64) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let raw = st.heap.alloc_local_ref(ref_id);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    #[inline]
    pub fn bytes(&mut self, data: &[u8]) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if data.len() > MAX_COMPAT_BINARY_BYTES {
            return Err(CompatBuildErr::SystemLimit);
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = alloc_binary_raw(&mut st.heap, data);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn bitstring(
        &mut self,
        bytes: &[u8],
        total_bits: usize,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let needed_bytes = total_bits.div_ceil(8);
        if needed_bytes > MAX_COMPAT_BINARY_BYTES {
            return Err(CompatBuildErr::SystemLimit);
        }
        let Some(slice) = bytes.get(..needed_bytes) else {
            return Err(CompatBuildErr::BadArg);
        };
        let rem_bits = (total_bits & 7) as u8;
        let mut st = self.frame.state.borrow_mut();
        if rem_bits == 0 {
            let raw = alloc_binary_raw(&mut st.heap, slice);
            return Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)));
        }
        let root_raw = alloc_binary_raw(&mut st.heap, slice);
        let sub_raw = dreamvm_core_heap::binary::alloc_sub_bin_raw(
            &mut st.heap,
            rem_bits,
            0,
            root_raw,
            0,
            total_bits >> 3,
        )
        .map_err(|e| match e {
            HeapErr::SystemLimit => CompatBuildErr::SystemLimit,
            _ => CompatBuildErr::BadArg,
        })?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(sub_raw)))
    }

    pub fn sub_bitstring(
        &mut self,
        bin: CompatBuilt<'call>,
        bit_offset: usize,
        bit_len: usize,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let raw = dreamvm_core_heap::binary::sub_bitstring_slice_raw(
            &mut st.heap,
            bin.raw(),
            bit_offset,
            bit_len,
        )
        .map_err(|e| match e {
            HeapErr::SystemLimit => CompatBuildErr::SystemLimit,
            _ => CompatBuildErr::BadArg,
        })?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    #[inline(always)]
    pub fn cons(
        &mut self,
        head: CompatBuilt<'call>,
        tail: CompatBuilt<'call>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let raw = st.heap.alloc_cons(head.raw(), tail.raw());
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn proper_list(
        &mut self,
        elems: &[CompatBuilt<'call>],
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if elems.len() > MAX_COMPAT_CONTAINER_LEN {
            return Err(CompatBuildErr::SystemLimit);
        }
        let mut st = self.frame.state.borrow_mut();
        let mut acc = RawWord::nil();
        for elem in elems.iter().rev() {
            acc = st.heap.alloc_cons(elem.raw(), acc);
        }
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(acc)))
    }

    pub fn improper_list(
        &mut self,
        elems: &[CompatBuilt<'call>],
        tail: CompatBuilt<'call>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if elems.len() > MAX_COMPAT_CONTAINER_LEN {
            return Err(CompatBuildErr::SystemLimit);
        }
        let mut st = self.frame.state.borrow_mut();
        let mut acc = tail.raw();
        for elem in elems.iter().rev() {
            acc = st.heap.alloc_cons(elem.raw(), acc);
        }
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(acc)))
    }

    pub fn string_charlist(&mut self, s: &str) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut chars: Vec<u32> = Vec::new();
        for ch in s.chars() {
            if chars.len() >= MAX_COMPAT_CONTAINER_LEN {
                return Err(CompatBuildErr::SystemLimit);
            }
            chars.push(ch as u32);
        }
        let mut st = self.frame.state.borrow_mut();
        let mut acc = RawWord::nil();
        for code in chars.into_iter().rev() {
            acc = st.heap.alloc_cons(RawWord::small(code as i64), acc);
        }
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(acc)))
    }

    pub fn tuple(
        &mut self,
        elems: &[CompatBuilt<'call>],
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if elems.len() > MAX_COMPAT_TUPLE_ARITY {
            return Err(CompatBuildErr::SystemLimit);
        }
        if elems.is_empty() {
            return Ok(CompatBuilt(BifVal::from_raw_unchecked_call(
                RawWord::EMPTY_TUPLE,
            )));
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = alloc_tuple_built_in_heap(&mut st.heap, elems);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    /// Constructs a canonical map (`FlatMap <= 32` co-sorted or content-hashed `HAMT > 32`)
    /// deduplicating keys with `beam_eq_exact_in_heap` (last-wins, matching `maps:from_list/1`).
    pub fn map_from_pairs(
        &mut self,
        pairs: &[(CompatBuilt<'call>, CompatBuilt<'call>)],
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if pairs.len() > MAX_COMPAT_CONTAINER_LEN {
            return Err(CompatBuildErr::SystemLimit);
        }
        let mut st = self.frame.state.borrow_mut();
        let mut unique: Vec<(RawWord, RawWord)> = Vec::with_capacity(pairs.len());
        for &(k, v) in pairs {
            let kr = k.raw();
            let vr = v.raw();
            if is_immediate_word(kr) {
                if let Some((_, existing_v)) = unique.iter_mut().find(|(ek, _)| *ek == kr) {
                    *existing_v = vr;
                    continue;
                }
            } else if let Some((_, existing_v)) = unique
                .iter_mut()
                .find(|(ek, _)| beam_eq_exact_in_heap(&st.heap, *ek, kr))
            {
                *existing_v = vr;
                continue;
            }
            unique.push((kr, vr));
        }
        let atoms = st.atoms;
        let raw = build_map_from_unique_pairs(&mut st.heap, atoms, unique)?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn map_put(
        &mut self,
        map: CompatBuilt<'call>,
        key: CompatBuilt<'call>,
        val: CompatBuilt<'call>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let atoms = st.atoms;
        let raw = map_put_in_heap(&mut st.heap, atoms, map.raw(), key.raw(), val.raw())?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn map_update(
        &mut self,
        map: CompatBuilt<'call>,
        key: CompatBuilt<'call>,
        val: CompatBuilt<'call>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let mut pairs =
            collect_map_pairs_in_heap(&st.heap, map.raw()).ok_or(CompatBuildErr::BadMap)?;
        let kr = key.raw();
        let Some((_, slot)) = pairs
            .iter_mut()
            .find(|(ek, _)| beam_eq_exact_in_heap(&st.heap, *ek, kr))
        else {
            return Err(CompatBuildErr::BadKey);
        };
        *slot = val.raw();
        let atoms = st.atoms;
        let raw = build_map_from_unique_pairs(&mut st.heap, atoms, pairs)?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn map_remove(
        &mut self,
        map: CompatBuilt<'call>,
        key: CompatBuilt<'call>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let mut pairs =
            collect_map_pairs_in_heap(&st.heap, map.raw()).ok_or(CompatBuildErr::BadMap)?;
        let orig_len = pairs.len();
        let kr = key.raw();
        pairs.retain(|(ek, _)| !beam_eq_exact_in_heap(&st.heap, *ek, kr));
        if pairs.len() == orig_len {
            return Ok(map);
        }
        let atoms = st.atoms;
        let raw = build_map_from_unique_pairs(&mut st.heap, atoms, pairs)?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn resource<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let id = match &mut st.resources {
            ResourceTableRef::BorrowedMut(tbl) => tbl.alloc_resource(value),
            ResourceTableRef::Shared(tbl) => tbl.alloc_resource(value),
            ResourceTableRef::None | ResourceTableRef::Borrowed(_) => {
                return Err(CompatBuildErr::NoResourceTable);
            }
        };
        let raw = alloc_cold_handle_in_heap(&mut st.heap, id);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn resource_with_dtor<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
        dtor: impl FnOnce(&dyn Any) + Send + 'static,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let id = match &mut st.resources {
            ResourceTableRef::BorrowedMut(tbl) => tbl.alloc_resource_with_dtor(value, dtor),
            ResourceTableRef::Shared(tbl) => tbl.alloc_resource_with_dtor(value, dtor),
            ResourceTableRef::None | ResourceTableRef::Borrowed(_) => {
                return Err(CompatBuildErr::NoResourceTable);
            }
        };
        let raw = alloc_cold_handle_in_heap(&mut st.heap, id);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn resource_arc<T: Any + Send + Sync + 'static>(
        &mut self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
    ) -> Result<(CompatBuilt<'call>, ResourceArc<T>), CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let (id, res_arc) = match &mut st.resources {
            ResourceTableRef::BorrowedMut(tbl) => tbl.alloc_resource_arc(arc, dtor),
            ResourceTableRef::Shared(tbl) => tbl.alloc_resource_arc(arc, dtor),
            ResourceTableRef::None | ResourceTableRef::Borrowed(_) => {
                return Err(CompatBuildErr::NoResourceTable);
            }
        };
        let raw = alloc_cold_handle_in_heap(&mut st.heap, id);
        Ok((CompatBuilt(BifVal::from_raw_unchecked_call(raw)), res_arc))
    }

    pub fn magic_ref(
        &mut self,
        payload: MagicRefPayload,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut st = self.frame.state.borrow_mut();
        let id = match &mut st.resources {
            ResourceTableRef::BorrowedMut(tbl) => tbl.alloc_magic_ref(payload),
            ResourceTableRef::Shared(tbl) => tbl.alloc_magic_ref(payload),
            ResourceTableRef::None | ResourceTableRef::Borrowed(_) => {
                return Err(CompatBuildErr::NoResourceTable);
            }
        };
        let raw = alloc_cold_handle_in_heap(&mut st.heap, id);
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    pub fn external_fun(
        &mut self,
        module: &str,
        function: &str,
        arity: u32,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if module.chars().count() > MAX_ATOM_CHARS || function.chars().count() > MAX_ATOM_CHARS {
            return Err(CompatBuildErr::SystemLimit);
        }
        if arity > 255 {
            return Err(CompatBuildErr::BadArg);
        }
        let mut st = self.frame.state.borrow_mut();
        let mod_id = st.atoms.intern(module) as u64;
        let fun_id = st.atoms.intern(function) as u64;
        let packed = (mod_id << 32) | fun_id;
        let raw = st.heap.alloc_closure(
            CLOSURE_FLAG_EXT_FUN,
            packed,
            &[RawWord::small(arity as i64)],
        );
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }

    /// Rehomes a [`CompatTermRef`] into this build's heap (zero-copy when already on the same frame;
    /// iterative DAG copy when from a different frame).
    pub fn rehome(
        &mut self,
        term: CompatTermRef<'_>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let same_frame = core::ptr::eq(
            self.frame as *const CompatCallFrame<'_> as *const (),
            term.frame as *const CompatCallFrame<'_> as *const (),
        );
        if same_frame || is_immediate_word(term.raw) {
            return Ok(CompatBuilt(BifVal::from_raw_unchecked_call(term.raw)));
        }
        let src_st = term.frame.state.borrow();
        let mut dst_st = self.frame.state.borrow_mut();
        let copied = copy_dag_between_heaps(&src_st.heap, term.raw, &mut dst_st.heap)?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(copied)))
    }

    /// Rehomes a self-contained `SPACE_DETACHED` [`DetachedTermSlab`] into this build's heap.
    pub fn rehome_slab(
        &mut self,
        slab: &DetachedTermSlab,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut dst_st = self.frame.state.borrow_mut();
        let raw = slab
            .copy_into_heap(&mut dst_st.heap)
            .map_err(|_| CompatBuildErr::BadArg)?;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(raw)))
    }
}

/// Zero-`dyn` compatibility call authority passed to every v1 `#[bif]` body.
pub struct CompatNativeCall<'call> {
    frame: &'call CompatCallFrame<'call>,
}

impl<'call> CompatNativeCall<'call> {
    #[inline(always)]
    pub const fn new(frame: &'call CompatCallFrame<'call>) -> Self {
        Self { frame }
    }

    #[inline(always)]
    pub const fn frame(&self) -> &'call CompatCallFrame<'call> {
        self.frame
    }

    /// Projects a freshly built [`CompatBuilt`] back into a [`CompatTermRef`] bound to this frame.
    #[inline(always)]
    pub const fn term_ref(&self, val: CompatBuilt<'call>) -> CompatTermRef<'call> {
        CompatTermRef {
            frame: self.frame,
            raw: val.0.raw(),
        }
    }

    /// Projects a [`BifVal`] into a [`CompatTermRef`] bound to this frame.
    #[inline(always)]
    pub const fn term_ref_val(&self, val: BifVal<'call>) -> CompatTermRef<'call> {
        CompatTermRef {
            frame: self.frame,
            raw: val.raw(),
        }
    }

    #[inline(always)]
    pub fn self_pid(&self) -> Option<RawWord> {
        self.frame.state.borrow().self_pid
    }

    #[inline(always)]
    pub fn reductions_remaining(&self) -> u32 {
        let st = self.frame.state.borrow();
        st.reductions_budget.saturating_sub(st.extra_reductions)
    }

    #[inline(always)]
    pub fn charge_extra_reductions(&mut self, reductions: u32) {
        let mut st = self.frame.state.borrow_mut();
        st.extra_reductions = st.extra_reductions.saturating_add(reductions);
    }

    #[inline(always)]
    pub fn take_extra_reductions(&mut self) -> u32 {
        self.frame.take_extra_reductions()
    }

    #[inline]
    pub fn intern_atom(&self, name: &str) -> Result<u32, CompatBuildErr> {
        if name.chars().count() > MAX_ATOM_CHARS {
            return Err(CompatBuildErr::SystemLimit);
        }
        Ok(self.frame.state.borrow().atoms.intern(name))
    }

    #[inline]
    pub fn existing_atom(&self, name: &str) -> Option<u32> {
        if name.chars().count() > MAX_ATOM_CHARS {
            return None;
        }
        self.frame.state.borrow().atoms.with_read_slice(|slice| {
            slice
                .iter()
                .enumerate()
                .skip(1)
                .find_map(|(idx, s)| (s == name).then_some(idx as u32))
        })
    }

    #[inline(always)]
    pub fn builder(&mut self) -> CompatNativeBuild<'_, 'call> {
        CompatNativeBuild { frame: self.frame }
    }

    #[inline(always)]
    pub fn build(
        &mut self,
        f: impl FnOnce(&mut CompatNativeBuild<'_, 'call>) -> Result<CompatBuilt<'call>, CompatBuildErr>,
    ) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        let mut b = CompatNativeBuild { frame: self.frame };
        f(&mut b)
    }

    #[inline(always)]
    pub fn return_built(
        &mut self,
        f: impl FnOnce(&mut CompatNativeBuild<'_, 'call>) -> Result<CompatBuilt<'call>, CompatBuildErr>,
    ) -> CompatOutcome<'call> {
        let mut b = CompatNativeBuild { frame: self.frame };
        match f(&mut b) {
            Ok(built) => CompatOutcome::ok(built.0),
            Err(err) => CompatOutcome::from_bif_err(err.into_bif_err()),
        }
    }

    #[inline(always)]
    pub const fn return_val(&mut self, val: BifVal<'call>) -> CompatOutcome<'call> {
        CompatOutcome::ok(val)
    }

    #[inline(always)]
    pub const fn return_term(&mut self, built: CompatBuilt<'call>) -> CompatOutcome<'call> {
        CompatOutcome::ok(built.0)
    }

    #[inline(always)]
    pub fn return_ref(&mut self, term: CompatTermRef<'_>) -> CompatOutcome<'call> {
        let mut b = CompatNativeBuild { frame: self.frame };
        match b.rehome(term) {
            Ok(built) => CompatOutcome::ok(built.0),
            Err(err) => CompatOutcome::from_bif_err(err.into_bif_err()),
        }
    }

    #[inline(always)]
    pub fn return_arg(&mut self, args: CompatBifArgs<'call>, index: usize) -> CompatOutcome<'call> {
        match args.raw_arg(index) {
            Some(v) => CompatOutcome::ok(v),
            None => self.badarg(),
        }
    }

    #[inline(always)]
    pub const fn return_ok(&mut self) -> CompatOutcome<'call> {
        CompatOutcome::ok(BifVal::atom(ATOM_OK))
    }

    #[inline(always)]
    pub const fn return_nil(&mut self) -> CompatOutcome<'call> {
        CompatOutcome::ok(BifVal::nil())
    }

    #[inline(always)]
    pub const fn return_bool(&mut self, v: bool) -> CompatOutcome<'call> {
        CompatOutcome::ok(BifVal::atom(if v { ATOM_TRUE } else { ATOM_FALSE }))
    }

    #[inline(always)]
    pub const fn return_atom(&mut self, atom_id: u32) -> CompatOutcome<'call> {
        CompatOutcome::ok(BifVal::atom(atom_id))
    }

    #[inline]
    pub fn return_atom_str(&mut self, name: &str) -> CompatOutcome<'call> {
        match self.intern_atom(name) {
            Ok(id) => CompatOutcome::ok(BifVal::atom(id)),
            Err(err) => CompatOutcome::from_bif_err(err.into_bif_err()),
        }
    }

    #[inline(always)]
    pub fn return_i64(&mut self, value: i64) -> CompatOutcome<'call> {
        if (SMALL_MIN..=SMALL_MAX).contains(&value) {
            return CompatOutcome::ok(BifVal::small(value));
        }
        self.return_i64_bigint_slow(value)
    }

    #[cold]
    #[inline(never)]
    fn return_i64_bigint_slow(&mut self, value: i64) -> CompatOutcome<'call> {
        cold_path();
        let mut st = self.frame.state.borrow_mut();
        let raw = from_i64(&mut st.heap, value);
        CompatOutcome::ok(BifVal::from_raw_unchecked_call(raw))
    }

    #[inline(always)]
    pub fn return_u64(&mut self, value: u64) -> CompatOutcome<'call> {
        if value <= SMALL_MAX as u64 {
            return CompatOutcome::ok(BifVal::small(value as i64));
        }
        self.return_u64_bigint_slow(value)
    }

    #[cold]
    #[inline(never)]
    fn return_u64_bigint_slow(&mut self, value: u64) -> CompatOutcome<'call> {
        cold_path();
        let mut st = self.frame.state.borrow_mut();
        let raw = from_u64(&mut st.heap, value);
        CompatOutcome::ok(BifVal::from_raw_unchecked_call(raw))
    }

    #[inline]
    pub fn return_f64(&mut self, value: f64) -> CompatOutcome<'call> {
        if !value.is_finite() {
            return self.badarg();
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = st.heap.alloc_float(value);
        CompatOutcome::ok(BifVal::from_raw_unchecked_call(raw))
    }

    #[inline]
    pub fn return_bytes(&mut self, bytes: &[u8]) -> CompatOutcome<'call> {
        if bytes.len() > MAX_COMPAT_BINARY_BYTES {
            return self.system_limit();
        }
        let mut st = self.frame.state.borrow_mut();
        let raw = alloc_binary_raw(&mut st.heap, bytes);
        CompatOutcome::ok(BifVal::from_raw_unchecked_call(raw))
    }

    #[inline]
    pub fn return_ok_built(
        &mut self,
        f: impl FnOnce(&mut CompatNativeBuild<'_, 'call>) -> Result<CompatBuilt<'call>, CompatBuildErr>,
    ) -> CompatOutcome<'call> {
        let mut b = CompatNativeBuild { frame: self.frame };
        match f(&mut b) {
            Ok(payload) => {
                let mut st = self.frame.state.borrow_mut();
                let tup = st.heap.alloc_tuple2(RawWord::atom(ATOM_OK), payload.raw());
                CompatOutcome::ok(BifVal::from_raw_unchecked_call(tup))
            }
            Err(err) => CompatOutcome::from_bif_err(err.into_bif_err()),
        }
    }

    #[inline]
    pub fn return_error_atom(&mut self, reason: &str) -> CompatOutcome<'call> {
        if reason.chars().count() > MAX_ATOM_CHARS {
            return self.system_limit();
        }
        let mut st = self.frame.state.borrow_mut();
        let reason_id = st.atoms.intern(reason);
        let tup = st
            .heap
            .alloc_tuple2(RawWord::atom(ATOM_ERROR), RawWord::atom(reason_id));
        CompatOutcome::ok(BifVal::from_raw_unchecked_call(tup))
    }

    #[inline]
    pub fn return_error_built(
        &mut self,
        f: impl FnOnce(&mut CompatNativeBuild<'_, 'call>) -> Result<CompatBuilt<'call>, CompatBuildErr>,
    ) -> CompatOutcome<'call> {
        let mut b = CompatNativeBuild { frame: self.frame };
        match f(&mut b) {
            Ok(payload) => {
                let mut st = self.frame.state.borrow_mut();
                let tup = st
                    .heap
                    .alloc_tuple2(RawWord::atom(ATOM_ERROR), payload.raw());
                CompatOutcome::ok(BifVal::from_raw_unchecked_call(tup))
            }
            Err(err) => CompatOutcome::from_bif_err(err.into_bif_err()),
        }
    }

    // --- Fast-Path & Cold-Outcome Error/Control Terminals ---

    #[inline(always)]
    pub const fn badarg(&self) -> CompatOutcome<'call> {
        CompatOutcome::from_bif_err(BifErr::BadArg)
    }

    #[inline(always)]
    pub const fn system_limit(&self) -> CompatOutcome<'call> {
        CompatOutcome::from_bif_err(BifErr::SystemLimit)
    }

    #[inline(always)]
    pub const fn badarity(&self) -> CompatOutcome<'call> {
        CompatOutcome::from_bif_err(BifErr::BadArity)
    }

    #[cold]
    #[inline(never)]
    pub fn badarg_culprit(&mut self, culprit_idx: u16) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class: ExcClass::Error,
            reason_detached_or_raw: CompatExceptionReason::None,
            culprit_idx: Some(culprit_idx),
            spec: Some(CompatExceptionSpec::Badarg),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn badarith(&mut self) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class: ExcClass::Error,
            reason_detached_or_raw: CompatExceptionReason::None,
            culprit_idx: None,
            spec: Some(CompatExceptionSpec::Badarith),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn function_clause(&mut self) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class: ExcClass::Error,
            reason_detached_or_raw: CompatExceptionReason::None,
            culprit_idx: None,
            spec: Some(CompatExceptionSpec::FunctionClause),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn raise(&mut self, spec: CompatExceptionSpec) -> CompatOutcome<'call> {
        let class = match spec {
            CompatExceptionSpec::ExitBadarg => ExcClass::Exit,
            _ => ExcClass::Error,
        };
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class,
            reason_detached_or_raw: CompatExceptionReason::None,
            culprit_idx: None,
            spec: Some(spec),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn raise_with_term(
        &mut self,
        class: ExcClass,
        spec: Option<CompatExceptionSpec>,
        reason: CompatBuilt<'call>,
    ) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class,
            reason_detached_or_raw: CompatExceptionReason::Raw(reason.raw()),
            culprit_idx: None,
            spec,
        })
    }

    #[cold]
    #[inline(never)]
    pub fn raise_badmap(&mut self, culprit: CompatTermRef<'call>) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class: ExcClass::Error,
            reason_detached_or_raw: CompatExceptionReason::Raw(culprit.raw),
            culprit_idx: None,
            spec: Some(CompatExceptionSpec::Badmap),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn raise_badrecord(&mut self, culprit: CompatTermRef<'call>) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class: ExcClass::Error,
            reason_detached_or_raw: CompatExceptionReason::Raw(culprit.raw),
            culprit_idx: None,
            spec: Some(CompatExceptionSpec::Badrecord),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn raise_badfield(
        &mut self,
        module_atom: u32,
        record_atom: u32,
        field: CompatTermRef<'call>,
    ) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class: ExcClass::Error,
            reason_detached_or_raw: CompatExceptionReason::Badfield {
                module_atom,
                record_atom,
                field_raw: field.raw,
            },
            culprit_idx: None,
            spec: Some(CompatExceptionSpec::Badfield),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn raise_user(
        &mut self,
        class: ExcClass,
        reason_arg: usize,
        top_frame_args_arg: Option<usize>,
        error_info: Option<CompatBuilt<'call>>,
        has_arglist: bool,
    ) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Exception {
            class,
            reason_detached_or_raw: CompatExceptionReason::UserRaise {
                reason_arg,
                top_frame_args_arg,
                error_info_raw: error_info.map(|b| b.raw()),
                has_arglist,
            },
            culprit_idx: None,
            spec: Some(CompatExceptionSpec::UserRaise),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn not_handled(&mut self) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::NotHandled)
    }

    #[cold]
    #[inline(never)]
    pub fn yield_bif(&mut self, cont: Box<dyn CoreYieldingBif>) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::Yield(cont))
    }

    #[cold]
    #[inline(never)]
    pub fn trap_future(
        &mut self,
        fut: Pin<Box<dyn Future<Output = CoreTrapResume> + Send>>,
    ) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::TrapFuture(fut))
    }

    #[cold]
    #[inline(never)]
    pub fn await_mailbox(&mut self, wait_req: CompatMailboxAwait) -> CompatOutcome<'call> {
        self.frame
            .set_cold_outcome(BifColdOutcome::AwaitMailbox(wait_req))
    }

    #[cold]
    #[inline(never)]
    pub fn exit_calling_self(&mut self) -> CompatOutcome<'call> {
        self.frame.set_cold_outcome(BifColdOutcome::ExitCallingSelf)
    }

    #[cold]
    #[inline(never)]
    pub fn trap_apply(&mut self, apply: CompatTrapApply) -> CompatOutcome<'call> {
        self.frame
            .set_cold_outcome(BifColdOutcome::TrapApply(apply))
    }

    #[inline(always)]
    pub fn begin_young_cursor(&mut self) -> CompatYoungCursorWriter<'call> {
        CompatYoungCursorWriter::new(self.frame)
    }
}

// ============================================================================
// `CompatYoungCursorWriter` (Direct `Young` + `OverflowScratch` Streaming)
// ============================================================================

struct InlineWordStack {
    inline: [RawWord; CURSOR_INLINE_STACK_CAP],
    inline_len: usize,
    spilled: Option<Vec<RawWord>>,
}

impl InlineWordStack {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            inline: [RawWord::NIL; CURSOR_INLINE_STACK_CAP],
            inline_len: 0,
            spilled: None,
        }
    }

    #[inline(always)]
    fn len(&self) -> usize {
        match &self.spilled {
            Some(v) => v.len(),
            None => self.inline_len,
        }
    }

    #[inline(always)]
    fn push(&mut self, word: RawWord) -> Result<(), CompatBuildErr> {
        if let Some(v) = &mut self.spilled {
            if v.len() >= MAX_COMPAT_CONTAINER_LEN {
                return Err(CompatBuildErr::SystemLimit);
            }
            v.push(word);
            return Ok(());
        }
        if let Some(slot) = self.inline.get_mut(self.inline_len) {
            *slot = word;
            self.inline_len += 1;
            return Ok(());
        }
        self.spill_and_push(word)
    }

    #[cold]
    #[inline(never)]
    fn spill_and_push(&mut self, word: RawWord) -> Result<(), CompatBuildErr> {
        cold_path();
        let mut v = Vec::with_capacity(CURSOR_INLINE_STACK_CAP * 2);
        if let Some(used) = self.inline.get(..self.inline_len) {
            v.extend_from_slice(used);
        }
        v.push(word);
        self.spilled = Some(v);
        Ok(())
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<RawWord> {
        if let Some(v) = &mut self.spilled {
            return v.pop();
        }
        if self.inline_len == 0 {
            return None;
        }
        self.inline_len -= 1;
        self.inline.get(self.inline_len).copied()
    }

    #[inline(always)]
    fn slice_from(&self, base: usize) -> Option<&[RawWord]> {
        match &self.spilled {
            Some(v) => v.get(base..),
            None => self.inline.get(base..self.inline_len),
        }
    }

    #[inline(always)]
    fn truncate(&mut self, base: usize) {
        if let Some(v) = &mut self.spilled {
            v.truncate(base);
        } else if base <= self.inline_len {
            self.inline_len = base;
        }
    }
}

struct InlineFrameStack {
    inline: [usize; CURSOR_INLINE_TUPLE_CAP],
    inline_len: usize,
    spilled: Option<Vec<usize>>,
}

impl InlineFrameStack {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            inline: [0; CURSOR_INLINE_TUPLE_CAP],
            inline_len: 0,
            spilled: None,
        }
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        match &self.spilled {
            Some(v) => v.is_empty(),
            None => self.inline_len == 0,
        }
    }

    #[inline(always)]
    fn push(&mut self, val: usize) {
        if let Some(v) = &mut self.spilled {
            v.push(val);
            return;
        }
        if let Some(slot) = self.inline.get_mut(self.inline_len) {
            *slot = val;
            self.inline_len += 1;
            return;
        }
        self.spill_and_push(val);
    }

    #[cold]
    #[inline(never)]
    fn spill_and_push(&mut self, val: usize) {
        cold_path();
        let mut v = Vec::with_capacity(CURSOR_INLINE_TUPLE_CAP * 2);
        if let Some(used) = self.inline.get(..self.inline_len) {
            v.extend_from_slice(used);
        }
        v.push(val);
        self.spilled = Some(v);
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<usize> {
        if let Some(v) = &mut self.spilled {
            return v.pop();
        }
        if self.inline_len == 0 {
            return None;
        }
        self.inline_len -= 1;
        self.inline.get(self.inline_len).copied()
    }
}

/// Streaming list/tuple builder writing directly into `Young` (with seamless `OverflowScratch`
/// `TAG_OVERFLOW` fallback if `Young` fills mid-stream) and transactional `Drop` rollback on abort.
pub struct CompatYoungCursorWriter<'call> {
    frame: &'call CompatCallFrame<'call>,
    stack: InlineWordStack,
    tuple_frames: InlineFrameStack,
    list_frames: InlineFrameStack,
    saved_young_top: usize,
    saved_bin_vheap: usize,
    saved_needs_gc: bool,
    saved_overflow_len: Option<usize>,
    committed: bool,
}

impl<'call> CompatYoungCursorWriter<'call> {
    #[inline(always)]
    fn new(frame: &'call CompatCallFrame<'call>) -> Self {
        let (saved_young_top, saved_bin_vheap, saved_needs_gc, saved_overflow_len) = {
            let st = frame.state.borrow();
            (
                st.heap.young_top,
                st.heap.bin_vheap_young,
                st.heap.needs_gc,
                st.heap.overflow.as_ref().map(|ov| ov.words.len()),
            )
        };
        Self {
            frame,
            stack: InlineWordStack::new(),
            tuple_frames: InlineFrameStack::new(),
            list_frames: InlineFrameStack::new(),
            saved_young_top,
            saved_bin_vheap,
            saved_needs_gc,
            saved_overflow_len,
            committed: false,
        }
    }

    #[inline(always)]
    pub fn write_nil(&mut self) -> Result<(), CompatBuildErr> {
        self.stack.push(RawWord::nil())
    }

    #[inline(always)]
    pub fn write_bool(&mut self, value: bool) -> Result<(), CompatBuildErr> {
        self.stack
            .push(RawWord::atom(if value { ATOM_TRUE } else { ATOM_FALSE }))
    }

    #[inline(always)]
    pub fn write_atom(&mut self, atom_id: u32) -> Result<(), CompatBuildErr> {
        self.stack.push(RawWord::atom(atom_id))
    }

    #[inline]
    pub fn write_atom_str(&mut self, name: &str) -> Result<(), CompatBuildErr> {
        if name.chars().count() > MAX_ATOM_CHARS {
            return Err(CompatBuildErr::SystemLimit);
        }
        let id = self.frame.state.borrow().atoms.intern(name);
        self.stack.push(RawWord::atom(id))
    }

    #[inline(always)]
    pub fn write_i64(&mut self, value: i64) -> Result<(), CompatBuildErr> {
        if (SMALL_MIN..=SMALL_MAX).contains(&value) {
            return self.stack.push(RawWord::small(value));
        }
        self.write_i64_bigint_slow(value)
    }

    #[cold]
    #[inline(never)]
    fn write_i64_bigint_slow(&mut self, value: i64) -> Result<(), CompatBuildErr> {
        cold_path();
        let raw = from_i64(&mut self.frame.state.borrow_mut().heap, value);
        self.stack.push(raw)
    }

    #[inline(always)]
    pub fn write_u64(&mut self, value: u64) -> Result<(), CompatBuildErr> {
        if value <= SMALL_MAX as u64 {
            return self.stack.push(RawWord::small(value as i64));
        }
        let raw = from_u64(&mut self.frame.state.borrow_mut().heap, value);
        self.stack.push(raw)
    }

    #[inline]
    pub fn write_f64(&mut self, value: f64) -> Result<(), CompatBuildErr> {
        if !value.is_finite() {
            return Err(CompatBuildErr::BadArg);
        }
        let raw = self.frame.state.borrow_mut().heap.alloc_float(value);
        self.stack.push(raw)
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), CompatBuildErr> {
        if bytes.len() > MAX_COMPAT_BINARY_BYTES {
            return Err(CompatBuildErr::SystemLimit);
        }
        let raw = alloc_binary_raw(&mut self.frame.state.borrow_mut().heap, bytes);
        self.stack.push(raw)
    }

    #[inline]
    pub fn write_built(&mut self, built: CompatBuilt<'call>) -> Result<(), CompatBuildErr> {
        self.stack.push(built.raw())
    }

    #[inline]
    pub fn write_arg(
        &mut self,
        args: CompatBifArgs<'call>,
        index: usize,
    ) -> Result<(), CompatBuildErr> {
        let v = args.raw_arg(index).ok_or(CompatBuildErr::BadArg)?;
        self.stack.push(v.raw())
    }

    #[inline]
    pub fn write_rehome(&mut self, term: CompatTermRef<'_>) -> Result<(), CompatBuildErr> {
        let mut b = CompatNativeBuild { frame: self.frame };
        let built = b.rehome(term)?;
        self.stack.push(built.raw())
    }

    /// Pops `(head, tail)` (pushed as `head`, then `tail`), allocates a 2-word cons cell
    /// directly in `Young` (or `OverflowScratch`), and pushes the new cons word.
    #[inline(always)]
    pub fn push_cons(&mut self) -> Result<(), CompatBuildErr> {
        let tail = self.stack.pop().ok_or(CompatBuildErr::CursorUnderflow)?;
        let head = self.stack.pop().ok_or(CompatBuildErr::CursorUnderflow)?;
        let raw = self.frame.state.borrow_mut().heap.alloc_cons(head, tail);
        self.stack.push(raw)
    }

    #[inline(always)]
    pub fn begin_tuple(&mut self) -> Result<(), CompatBuildErr> {
        self.tuple_frames.push(self.stack.len());
        Ok(())
    }

    #[inline(always)]
    pub fn end_tuple(&mut self) -> Result<(), CompatBuildErr> {
        let base = self
            .tuple_frames
            .pop()
            .ok_or(CompatBuildErr::CursorUnderflow)?;
        let raw = {
            let elems = self
                .stack
                .slice_from(base)
                .ok_or(CompatBuildErr::CursorUnderflow)?;
            if elems.len() > MAX_COMPAT_TUPLE_ARITY {
                return Err(CompatBuildErr::SystemLimit);
            }
            if elems.is_empty() {
                RawWord::EMPTY_TUPLE
            } else {
                alloc_tuple_words_in_heap(&mut self.frame.state.borrow_mut().heap, elems)
            }
        };
        self.stack.truncate(base);
        self.stack.push(raw)
    }

    #[inline(always)]
    pub fn begin_list(&mut self) -> Result<(), CompatBuildErr> {
        self.list_frames.push(self.stack.len());
        Ok(())
    }

    #[inline]
    pub fn end_list(&mut self) -> Result<(), CompatBuildErr> {
        let base = self
            .list_frames
            .pop()
            .ok_or(CompatBuildErr::CursorUnderflow)?;
        let raw = {
            let elems = self
                .stack
                .slice_from(base)
                .ok_or(CompatBuildErr::CursorUnderflow)?;
            if elems.len() > MAX_COMPAT_CONTAINER_LEN {
                return Err(CompatBuildErr::SystemLimit);
            }
            let mut st = self.frame.state.borrow_mut();
            let mut acc = RawWord::nil();
            for &elem in elems.iter().rev() {
                acc = st.heap.alloc_cons(elem, acc);
            }
            acc
        };
        self.stack.truncate(base);
        self.stack.push(raw)
    }

    #[inline]
    pub fn end_improper_list(&mut self) -> Result<(), CompatBuildErr> {
        let base = self
            .list_frames
            .pop()
            .ok_or(CompatBuildErr::CursorUnderflow)?;
        let tail = self.stack.pop().ok_or(CompatBuildErr::CursorUnderflow)?;
        if self.stack.len() < base {
            return Err(CompatBuildErr::CursorUnderflow);
        }
        let raw = {
            let elems = self
                .stack
                .slice_from(base)
                .ok_or(CompatBuildErr::CursorUnderflow)?;
            if elems.len() > MAX_COMPAT_CONTAINER_LEN {
                return Err(CompatBuildErr::SystemLimit);
            }
            let mut st = self.frame.state.borrow_mut();
            let mut acc = tail;
            for &elem in elems.iter().rev() {
                acc = st.heap.alloc_cons(elem, acc);
            }
            acc
        };
        self.stack.truncate(base);
        self.stack.push(raw)
    }

    #[inline(always)]
    pub fn finish(mut self) -> Result<CompatBuilt<'call>, CompatBuildErr> {
        if !self.tuple_frames.is_empty() || !self.list_frames.is_empty() || self.stack.len() != 1 {
            return Err(CompatBuildErr::UnclosedContainer);
        }
        let root = self.stack.pop().ok_or(CompatBuildErr::CursorUnderflow)?;
        self.committed = true;
        Ok(CompatBuilt(BifVal::from_raw_unchecked_call(root)))
    }

    #[inline(always)]
    pub fn finish_into_outcome(self) -> CompatOutcome<'call> {
        match self.finish() {
            Ok(built) => CompatOutcome::ok(built.0),
            Err(err) => CompatOutcome::from_bif_err(err.into_bif_err()),
        }
    }
}

impl Drop for CompatYoungCursorWriter<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut st = self.frame.state.borrow_mut();
            st.heap.young_top = self.saved_young_top;
            st.heap.bin_vheap_young = self.saved_bin_vheap;
            st.heap.needs_gc = self.saved_needs_gc;
            match self.saved_overflow_len {
                None => st.heap.overflow = None,
                Some(len) => {
                    if let Some(ov) = &mut st.heap.overflow {
                        ov.words.truncate(len);
                    }
                }
            }
        }
    }
}

// ============================================================================
// `CompatProcessBifHost` (`wants_process = true` Zero-`Arc` Trait Adapter)
// ============================================================================

/// Opaque, zero-`Arc` loader file source transferred by `take_loader_file_source`.
pub struct CompatLoaderFileSource(pub Box<dyn Any + Send>);

impl fmt::Debug for CompatLoaderFileSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CompatLoaderFileSource(<opaque>)")
    }
}

/// Zero-`Arc` host capability trait covering v1 `ProcessBifContext` queries (`142` sites).
pub trait CompatProcessBifHost {
    fn current_pid(&self) -> Option<RawWord>;
    fn is_local_pid(&self, pid: RawWord) -> bool;
    fn local_node_atom(&self) -> u32 {
        0
    }
    fn is_local_node_atom(&self, _node_atom: u32) -> bool {
        false
    }
    fn mint_reference(&mut self) -> u64;
    fn whereis_name(&self, name_atom: u32) -> Option<RawWord>;
    fn current_group_leader(&self) -> Option<RawWord>;
    fn take_loader_file_source(&mut self) -> Option<CompatLoaderFileSource> {
        None
    }
    fn is_exported(&self, _module_atom: u32, _function_atom: u32, _arity: u32) -> bool {
        false
    }
    fn registered_names(&self) -> Vec<u32> {
        Vec::new()
    }
    fn live_pids(&self) -> Vec<RawWord> {
        Vec::new()
    }
    fn monitor_active(&self, _ref_word: RawWord) -> bool {
        false
    }
    fn on_apply_mfa(
        &mut self,
        _module_atom: u32,
        _function_atom: u32,
        _args: &[RawWord],
    ) -> Result<(), CompatBuildErr> {
        Ok(())
    }
    fn on_apply_fun(&mut self, _fun: RawWord, _args: &[RawWord]) -> Result<(), CompatBuildErr> {
        Ok(())
    }
}

/// Borrowed process capability facade passed to `wants_process = true` v1 `#[bif]` bodies.
pub struct CompatProcessCtx<'host> {
    host: &'host mut dyn CompatProcessBifHost,
}

impl<'host> CompatProcessCtx<'host> {
    #[inline(always)]
    pub fn new(host: &'host mut dyn CompatProcessBifHost) -> Self {
        Self { host }
    }

    #[inline(always)]
    pub fn current_pid(&self) -> Option<RawWord> {
        self.host.current_pid()
    }

    #[inline(always)]
    pub fn is_local_pid(&self, pid: RawWord) -> bool {
        self.host.is_local_pid(pid)
    }

    #[inline(always)]
    pub fn local_node_atom(&self) -> u32 {
        self.host.local_node_atom()
    }

    #[inline(always)]
    pub fn is_local_node_atom(&self, node_atom: u32) -> bool {
        self.host.is_local_node_atom(node_atom)
    }

    #[inline(always)]
    pub fn mint_reference_id(&mut self) -> u64 {
        self.host.mint_reference()
    }

    #[inline]
    pub fn mint_reference<'call>(
        &mut self,
        call: &mut CompatNativeCall<'call>,
    ) -> CompatBuilt<'call> {
        let id = self.host.mint_reference();
        let mut b = call.builder();
        match b.local_ref(id) {
            Ok(built) => built,
            Err(_) => CompatBuilt(BifVal::nil()),
        }
    }

    #[inline(always)]
    pub fn whereis_name(&self, name_atom: u32) -> Option<RawWord> {
        self.host.whereis_name(name_atom)
    }

    #[inline(always)]
    pub fn current_group_leader(&self) -> Option<RawWord> {
        self.host.current_group_leader()
    }

    #[inline(always)]
    pub fn take_loader_file_source(&mut self) -> Option<CompatLoaderFileSource> {
        self.host.take_loader_file_source()
    }

    #[inline(always)]
    pub fn is_exported(&self, module_atom: u32, function_atom: u32, arity: u32) -> bool {
        self.host.is_exported(module_atom, function_atom, arity)
    }

    #[inline]
    pub fn registered_names(&self) -> Vec<u32> {
        self.host.registered_names()
    }

    #[inline]
    pub fn live_pids(&self) -> Vec<RawWord> {
        self.host.live_pids()
    }

    #[inline(always)]
    pub fn monitor_active(&self, ref_word: RawWord) -> bool {
        self.host.monitor_active(ref_word)
    }

    pub fn apply_mfa<'call>(
        &mut self,
        call: &mut CompatNativeCall<'call>,
        module_atom: u32,
        function_atom: u32,
        arguments: Vec<RawWord>,
        resume: CompatApplyResume,
    ) -> CompatOutcome<'call> {
        if let Err(err) = self
            .host
            .on_apply_mfa(module_atom, function_atom, &arguments)
        {
            return CompatOutcome::from_bif_err(err.into_bif_err());
        }
        call.trap_apply(CompatTrapApply {
            target: CompatApplyTarget::Mfa {
                module_atom,
                function_atom,
            },
            arguments,
            resume,
        })
    }

    pub fn apply_fun<'call>(
        &mut self,
        call: &mut CompatNativeCall<'call>,
        fun: RawWord,
        arguments: Vec<RawWord>,
        resume: CompatApplyResume,
    ) -> CompatOutcome<'call> {
        if let Err(err) = self.host.on_apply_fun(fun, &arguments) {
            return CompatOutcome::from_bif_err(err.into_bif_err());
        }
        call.trap_apply(CompatTrapApply {
            target: CompatApplyTarget::Fun(fun),
            arguments,
            resume,
        })
    }
}

/// Standalone zero-`Arc` [`CompatProcessBifHost`] for standalone tests and minimal callers.
pub struct StandaloneCompatProcessHost {
    pub self_pid: RawWord,
    pub group_leader: Option<RawWord>,
    pub local_node_atom: u32,
    pub registered: HashMap<u32, RawWord>,
    pub exports: Vec<(u32, u32, u32)>,
    pub loader_file_source: Option<CompatLoaderFileSource>,
    pub live_pids_list: Vec<RawWord>,
}

impl StandaloneCompatProcessHost {
    pub fn new(self_pid: RawWord) -> Self {
        Self {
            self_pid,
            group_leader: Some(self_pid),
            local_node_atom: 0,
            registered: HashMap::new(),
            exports: Vec::new(),
            loader_file_source: None,
            live_pids_list: vec![self_pid],
        }
    }
}

impl CompatProcessBifHost for StandaloneCompatProcessHost {
    fn current_pid(&self) -> Option<RawWord> {
        Some(self.self_pid)
    }

    fn is_local_pid(&self, pid: RawWord) -> bool {
        (pid.0 & IMM_BYTE_MASK) == IMM_PID_TAG
    }

    fn local_node_atom(&self) -> u32 {
        self.local_node_atom
    }

    fn is_local_node_atom(&self, node_atom: u32) -> bool {
        node_atom == self.local_node_atom
    }

    fn mint_reference(&mut self) -> u64 {
        NEXT_COMPAT_REF_ID.fetch_add(1, AtomicOrd::Relaxed)
    }

    fn whereis_name(&self, name_atom: u32) -> Option<RawWord> {
        self.registered.get(&name_atom).copied()
    }

    fn current_group_leader(&self) -> Option<RawWord> {
        self.group_leader
    }

    fn take_loader_file_source(&mut self) -> Option<CompatLoaderFileSource> {
        self.loader_file_source.take()
    }

    fn is_exported(&self, module_atom: u32, function_atom: u32, arity: u32) -> bool {
        self.exports
            .iter()
            .any(|&(m, f, a)| m == module_atom && f == function_atom && a == arity)
    }

    fn registered_names(&self) -> Vec<u32> {
        self.registered.keys().copied().collect()
    }

    fn live_pids(&self) -> Vec<RawWord> {
        self.live_pids_list.clone()
    }
}

// ============================================================================
// Uniform Zero-`sret` Dispatch Into `CoreBifFn` & `--emit=asm` Probes
// ============================================================================

/// Canonical v1 stateless `#[bif]` function pointer.
pub type CompatStatelessBifFn =
    for<'call> fn(&mut CompatNativeCall<'call>, CompatBifArgs<'call>) -> CompatOutcome<'call>;

/// Canonical v1 process-aware `#[bif]` function pointer.
pub type CompatProcessBifFn = for<'call> fn(
    RawWord,
    &mut CompatNativeCall<'call>,
    CompatBifArgs<'call>,
    &mut CompatProcessCtx<'_>,
) -> CompatOutcome<'call>;

/// Uniform v1 entry descriptor bridging both stateless and process-aware v1 `#[bif]`s.
#[derive(Clone, Copy)]
pub enum CompatV1BifKind {
    Stateless(CompatStatelessBifFn),
    Process(CompatProcessBifFn),
}

/// Executes a stateless v1 closure directly over `&mut BifCtx<'call>`, returning `BifRet<'call>`
/// in `%rax` (`0` `sret` spills, `0 B` heap alloc on fast path).
#[inline(always)]
pub fn with_compat_call<'call, R>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    self_pid: Option<RawWord>,
    reductions_budget: u32,
    args: &[BifVal<'call>],
    f: impl for<'env> FnOnce(&mut CompatNativeCall<'env>, CompatBifArgs<'env>) -> R,
) -> R {
    let young_top_slot = &mut ctx.heap.young_top;
    let bin_vheap_slot = &mut ctx.heap.bin_vheap_young;
    let needs_gc_slot = &mut ctx.heap.needs_gc;
    let overflow_slot = &mut ctx.heap.overflow;
    let reborrowed = HeapMut {
        young: ctx.heap.young,
        young_top: *young_top_slot,
        old: ctx.heap.old,
        lit: ctx.heap.lit,
        bins: ctx.heap.bins,
        bin_vheap_young: *bin_vheap_slot,
        bin_vheap_limit: ctx.heap.bin_vheap_limit,
        needs_gc: *needs_gc_slot,
        overflow: overflow_slot.take(),
    };
    let mut stack_args = [BifVal::nil(); 8];
    let mut heap_args: Vec<BifVal<'_>> = Vec::new();
    let frame = CompatCallFrame::new(reborrowed, atoms, resources, self_pid, reductions_budget);
    let guard = DropGuard::new(
        (
            young_top_slot,
            bin_vheap_slot,
            needs_gc_slot,
            overflow_slot,
            &frame,
        ),
        |(yt, bv, ng, ov, frame_ref)| {
            let mut st = frame_ref.state.borrow_mut();
            *yt = st.heap.young_top;
            *bv = st.heap.bin_vheap_young;
            *ng = st.heap.needs_gc;
            *ov = st.heap.overflow.take();
        },
    );
    let arg_slice: &[BifVal<'_>] = if args.len() <= 8 {
        for (dst, src) in stack_args.iter_mut().zip(args.iter()) {
            *dst = BifVal::from_raw_unchecked_call(src.raw());
        }
        stack_args.get(..args.len()).unwrap_or(&[])
    } else {
        heap_args.reserve_exact(args.len());
        for src in args {
            heap_args.push(BifVal::from_raw_unchecked_call(src.raw()));
        }
        &heap_args
    };
    let mut call = CompatNativeCall::new(&frame);
    let bif_args = CompatBifArgs::new(&frame, arg_slice);
    let out = f(&mut call, bif_args);
    drop(guard);
    out
}

/// Dispatches a stateless v1 `#[bif]` onto `&mut BifCtx<'call>` returning `BifRet<'call>` in `%rax`.
#[inline(always)]
pub fn dispatch_stateless_v1<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    args: &[BifVal<'call>],
    cold_out: Option<&mut Option<Box<BifColdOutcome>>>,
    func: CompatStatelessBifFn,
) -> BifRet<'call> {
    let mut cold_captured: Option<Box<BifColdOutcome>> = None;
    let ret = with_compat_call(
        ctx,
        atoms,
        resources,
        None,
        u32::MAX,
        args,
        |call, bif_args| {
            let outcome = func(call, bif_args);
            if outcome.is_cold() {
                cold_path();
                cold_captured = call.frame().take_cold_outcome();
                return CompatOutcome::cold_bif_ret();
            }
            match outcome.into_result() {
                Ok(v) => BifRet::ok(BifVal::from_raw_unchecked_call(v.raw())),
                Err(e) => BifRet::err(e),
            }
        },
    );
    if let Some(cold) = cold_captured {
        if let Some(slot) = cold_out {
            *slot = Some(cold);
        } else {
            PENDING_COLD_OUTCOME.with(|cell| {
                *cell.borrow_mut() = Some(cold);
            });
        }
    }
    ret
}

/// Dispatches a process-aware v1 `#[bif]` onto `&mut BifCtx<'call>` returning `BifRet<'call>` in `%rax`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub fn dispatch_process_v1<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    caller_pid: RawWord,
    host: &mut dyn CompatProcessBifHost,
    args: &[BifVal<'call>],
    cold_out: Option<&mut Option<Box<BifColdOutcome>>>,
    func: CompatProcessBifFn,
) -> BifRet<'call> {
    let mut cold_captured: Option<Box<BifColdOutcome>> = None;
    let ret = with_compat_call(
        ctx,
        atoms,
        resources,
        Some(caller_pid),
        u32::MAX,
        args,
        |call, bif_args| {
            let mut pctx = CompatProcessCtx::new(host);
            let outcome = func(caller_pid, call, bif_args, &mut pctx);
            if outcome.is_cold() {
                cold_path();
                cold_captured = call.frame().take_cold_outcome();
                return CompatOutcome::cold_bif_ret();
            }
            match outcome.into_result() {
                Ok(v) => BifRet::ok(BifVal::from_raw_unchecked_call(v.raw())),
                Err(e) => BifRet::err(e),
            }
        },
    );
    if let Some(cold) = cold_captured {
        if let Some(slot) = cold_out {
            *slot = Some(cold);
        } else {
            PENDING_COLD_OUTCOME.with(|cell| {
                *cell.borrow_mut() = Some(cold);
            });
        }
    }
    ret
}

/// Uniform `CoreBifFn` adapter dispatching a [`CompatV1BifKind`] over [`CoreBifEnv`].
#[inline(always)]
pub fn dispatch_v1_as_core_bif<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    kind: CompatV1BifKind,
    host: Option<&mut dyn CompatProcessBifHost>,
) -> BifRet<'call> {
    match kind {
        CompatV1BifKind::Stateless(func) => {
            dispatch_stateless_v1(env.ctx, env.atoms, ResourceTableRef::None, args, None, func)
        }
        CompatV1BifKind::Process(func) => match host {
            Some(h) => dispatch_process_v1(
                env.ctx,
                env.atoms,
                ResourceTableRef::None,
                env.self_pid,
                h,
                args,
                None,
                func,
            ),
            None => {
                let mut standalone = StandaloneCompatProcessHost::new(env.self_pid);
                dispatch_process_v1(
                    env.ctx,
                    env.atoms,
                    ResourceTableRef::None,
                    env.self_pid,
                    &mut standalone,
                    args,
                    None,
                    func,
                )
            }
        },
    }
}

/// Non-generic `--emit=asm` verification probe for stateless v1 `#[bif]` dispatch
/// (`0` `sret` spills, `0` `panic_bounds_check`, `0 B` heap alloc on fast path).
#[inline(never)]
pub fn compat_stateless_bif_add_probe<'call>(
    ctx: &mut BifCtx<'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    fn add_i64_v1<'c>(
        call: &mut CompatNativeCall<'c>,
        args: CompatBifArgs<'c>,
    ) -> CompatOutcome<'c> {
        let Ok(x) = args.with_term_ref(0, |t| t.as_i64()) else {
            return call.badarg();
        };
        let Ok(y) = args.with_term_ref(1, |t| t.as_i64()) else {
            return call.badarg();
        };
        let (Some(x), Some(y)) = (x, y) else {
            return call.badarg();
        };
        match x.checked_add(y) {
            Some(sum) => call.return_i64(sum),
            None => call.badarg(),
        }
    }
    dispatch_stateless_v1(
        ctx,
        &PROBE_BOOTSTRAP_ATOMS,
        ResourceTableRef::None,
        args,
        None,
        add_i64_v1,
    )
}

/// Non-generic `--emit=asm` verification probe for `CompatYoungCursorWriter` tuple construction
/// (`0` `sret` spills, `0` `panic_bounds_check`, direct write into `Young`).
#[inline(never)]
pub fn compat_cursor_tuple_probe<'call>(
    ctx: &mut BifCtx<'call>,
    a: BifVal<'call>,
    b: BifVal<'call>,
) -> BifRet<'call> {
    fn tuple_v1<'c>(call: &mut CompatNativeCall<'c>, args: CompatBifArgs<'c>) -> CompatOutcome<'c> {
        let mut cur = call.begin_young_cursor();
        if cur.begin_tuple().is_err()
            || cur.write_atom(ATOM_OK).is_err()
            || cur.write_arg(args, 0).is_err()
            || cur.write_arg(args, 1).is_err()
            || cur.end_tuple().is_err()
        {
            return call.badarg();
        }
        cur.finish_into_outcome()
    }
    let args = [a, b];
    dispatch_stateless_v1(
        ctx,
        &PROBE_BOOTSTRAP_ATOMS,
        ResourceTableRef::None,
        &args,
        None,
        tuple_v1,
    )
}

// ============================================================================
// Heap Helpers: Boxed-Identity-Safe Maps, `HAMT`, Binaries, & DAG Copy
// ============================================================================

#[inline(always)]
fn alloc_tuple_words_in_heap(heap: &mut HeapMut<'_>, elems: &[RawWord]) -> RawWord {
    let any_ov = elems.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let top = heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(1 + elems.len())
        && let Some(dst) = heap.young.get_mut(top..end)
        && let Some((hdr_slot, body_slots)) = dst.split_first_mut()
        && body_slots.len() == elems.len()
    {
        *hdr_slot = RawWord::tuple_header(elems.len());
        for (d, s) in body_slots.iter_mut().zip(elems.iter()) {
            *d = *s;
        }
        heap.young_top = end;
        return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_tuple(elems)
}

#[inline(always)]
fn alloc_tuple_built_in_heap(heap: &mut HeapMut<'_>, elems: &[CompatBuilt<'_>]) -> RawWord {
    if elems.len() <= 16 {
        let mut buf = [RawWord::NIL; 16];
        for (d, s) in buf.iter_mut().zip(elems.iter()) {
            *d = s.raw();
        }
        let slice = buf.get(..elems.len()).unwrap_or(&[]);
        return alloc_tuple_words_in_heap(heap, slice);
    }
    let vec: Vec<RawWord> = elems.iter().map(|e| e.raw()).collect();
    alloc_tuple_words_in_heap(heap, &vec)
}

fn unpack_heap_bin_inline(
    words: &[RawWord],
    byte_off: usize,
    byte_len: usize,
) -> Option<[u8; ON_HEAP_BIN_LIMIT]> {
    if byte_len > ON_HEAP_BIN_LIMIT {
        return None;
    }
    let mut out = [0u8; ON_HEAP_BIN_LIMIT];
    for (idx, dst) in out.iter_mut().take(byte_len).enumerate() {
        let abs = byte_off + idx;
        let w = words.get(abs >> 3)?.0;
        *dst = ((w >> ((abs & 7) * 8)) & 0xFF) as u8;
    }
    Some(out)
}

fn unpack_heap_bin_words(words: &[RawWord], byte_off: usize, byte_len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(byte_len);
    for idx in 0..byte_len {
        let abs = byte_off + idx;
        let w = words.get(abs >> 3)?.0;
        out.push(((w >> ((abs & 7) * 8)) & 0xFF) as u8);
    }
    Some(out)
}

fn freeze_or_clone_refc(
    bins: &mut OffHeapBinTable,
    bin_id: u32,
    total_len: usize,
) -> Option<Arc<TrackedBinBox>> {
    let slot = bins.slots.get(bin_id as usize)?;
    match slot.backing.as_ref()? {
        BinBacking::Shared(arc) => {
            if total_len <= arc.len() {
                Some(Arc::clone(arc))
            } else {
                None
            }
        }
        BinBacking::Writable(_) => bins.freeze_to_shared(bin_id, total_len),
    }
}

fn read_root_byte(heap: &HeapMut<'_>, orig_word: RawWord, abs_byte: usize) -> Option<u8> {
    let tail = heap.object_tail(orig_word, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let total = RawWord::header_payload(hdr);
            if abs_byte >= total {
                return None;
            }
            let w = tail.get(1 + (abs_byte >> 3))?.0;
            Some(((w >> ((abs_byte & 7) * 8)) & 0xFF) as u8)
        }
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            if abs_byte >= total {
                return None;
            }
            let bin_id = tail.get(1)?.0 as u32;
            heap.bins.get_slice(bin_id, total)?.get(abs_byte).copied()
        }
        _ => None,
    }
}

fn extract_unaligned_whole_bytes(
    heap: &HeapMut<'_>,
    orig: RawWord,
    byte_off: usize,
    bit_off_rem: u8,
    byte_len: usize,
) -> Option<Vec<u8>> {
    if byte_len == 0 {
        return Some(Vec::new());
    }
    let base_bit = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
    let mut out = Vec::with_capacity(byte_len);
    for byte_i in 0..byte_len {
        let bit_start = base_bit + byte_i * 8;
        let mut acc = 0u8;
        for b in 0..8 {
            let abs_bit = bit_start + b;
            let src_byte = read_root_byte(heap, orig, abs_bit >> 3)?;
            let bit = (src_byte >> (7 - (abs_bit & 7))) & 1;
            acc = (acc << 1) | bit;
        }
        out.push(acc);
    }
    Some(out)
}

fn collect_map_pairs_in_heap(heap: &HeapMut<'_>, map: RawWord) -> Option<Vec<(RawWord, RawWord)>> {
    let tail = heap.object_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity == 0 {
                return Some(Vec::new());
            }
            if arity > MAX_FLATMAP_ARITY {
                return None;
            }
            let kt_word = *tail.get(1)?;
            let kt_tail = heap.object_tail(kt_word, TAG_BOXED)?;
            let kt_hdr = kt_tail.first()?.0;
            if (kt_hdr & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE {
                return None;
            }
            let keys = kt_tail.get(1..1 + arity)?;
            let vals = tail.get(2..2 + arity)?;
            let mut out = Vec::with_capacity(arity);
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                out.push((k, v));
            }
            Some(out)
        }
        HDR_HAMT_NODE => {
            let mut out = Vec::new();
            let mut stack = vec![map];
            while let Some(node) = stack.pop() {
                let ns = heap.object_tail(node, TAG_BOXED)?;
                let nhdr = ns.first()?.0;
                if (nhdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
                    return None;
                }
                let len = RawWord::hamt_child_len(nhdr);
                let children = ns.get(1..1 + len)?;
                for &c in children {
                    if is_cons_word(c) {
                        let kv = heap.object_tail(c, TAG_CONS)?.get(..2)?;
                        let &[k, v] = kv else {
                            return None;
                        };
                        out.push((k, v));
                    } else {
                        stack.push(c);
                    }
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn hamt_key_hash_in_heap(heap: &HeapMut<'_>, atoms: &AtomTable, key: RawWord) -> Option<u32> {
    if is_immediate_word(key) {
        return Some(key.phash2_mix32());
    }
    atoms
        .with_read_slice(|atom_slice| {
            let src = CompatHashSource {
                heap,
                atoms: atom_slice,
                root: key,
            };
            make_hash2(&src)
        })
        .ok()
        .map(|o| o.hash)
}

fn map_lookup_in_heap(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    map: RawWord,
    key: RawWord,
) -> Option<Option<RawWord>> {
    let tail = heap.object_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity == 0 {
                return Some(None);
            }
            if arity > MAX_FLATMAP_ARITY {
                return None;
            }
            let kt_word = *tail.get(1)?;
            let kt_tail = heap.object_tail(kt_word, TAG_BOXED)?;
            let keys = kt_tail.get(1..1 + arity)?;
            let vals = tail.get(2..2 + arity)?;
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                if beam_eq_exact_in_heap(heap, k, key) {
                    return Some(Some(v));
                }
            }
            Some(None)
        }
        HDR_HAMT_NODE => {
            let Some(hash) = hamt_key_hash_in_heap(heap, atoms, key) else {
                return Some(None);
            };
            let mut node = map;
            let mut shift = 0u32;
            loop {
                let n_tail = heap.object_tail(node, TAG_BOXED)?;
                let nhdr = n_tail.first()?.0;
                if (nhdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
                    return None;
                }
                if RawWord::is_hamt_collision(nhdr) {
                    let len = RawWord::hamt_child_len(nhdr);
                    let pairs = n_tail.get(1..1 + len)?;
                    for &leaf in pairs {
                        let kv = heap.object_tail(leaf, TAG_CONS)?.get(..2)?;
                        let &[lk, lv] = kv else {
                            return None;
                        };
                        if beam_eq_exact_in_heap(heap, lk, key) {
                            return Some(Some(lv));
                        }
                    }
                    return Some(None);
                }
                let bit = 1u32 << (hash.unbounded_shr(shift) & 0x1F);
                let bitmap = RawWord::hamt_bitmap(nhdr);
                if (bitmap & bit) == 0 {
                    return Some(None);
                }
                let slot = (bitmap & (bit - 1)).count_ones() as usize;
                let entry = *n_tail.get(1 + slot)?;
                if is_cons_word(entry) {
                    let kv = heap.object_tail(entry, TAG_CONS)?.get(..2)?;
                    let &[lk, lv] = kv else {
                        return None;
                    };
                    return if beam_eq_exact_in_heap(heap, lk, key) {
                        Some(Some(lv))
                    } else {
                        Some(None)
                    };
                }
                node = entry;
                shift += 5;
                if shift > 35 {
                    return Some(None);
                }
            }
        }
        _ => None,
    }
}

fn alloc_hamt_bitmap_in_heap(
    heap: &mut HeapMut<'_>,
    count_hint: u32,
    bitmap: u32,
    slots: &[RawWord],
) -> RawWord {
    let any_ov = slots.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 1 + slots.len();
    let top = heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(total)
        && let Some(dst) = heap.young.get_mut(top..end)
        && let Some((hdr_slot, body_slots)) = dst.split_first_mut()
        && body_slots.len() == slots.len()
    {
        *hdr_slot = RawWord::hamt_bitmap_header(count_hint, bitmap);
        for (d, s) in body_slots.iter_mut().zip(slots.iter()) {
            *d = *s;
        }
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut()
        .alloc_hamt_bitmap(count_hint, bitmap, slots)
}

fn alloc_hamt_collision_in_heap(heap: &mut HeapMut<'_>, leaves: &[RawWord]) -> RawWord {
    let any_ov = leaves.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 1 + leaves.len();
    let top = heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(total)
        && let Some(dst) = heap.young.get_mut(top..end)
        && let Some((hdr_slot, body_slots)) = dst.split_first_mut()
        && body_slots.len() == leaves.len()
    {
        *hdr_slot = RawWord::hamt_collision_header(leaves.len());
        for (d, s) in body_slots.iter_mut().zip(leaves.iter()) {
            *d = *s;
        }
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_hamt_collision(leaves)
}

enum HamtBuildWork {
    Partition {
        entries: Vec<(RawWord, RawWord, u32)>,
        shift: u32,
    },
    Assemble {
        count_hint: u32,
        bitmap: u32,
        child_count: usize,
    },
}

fn build_hamt_from_hashed_entries(
    heap: &mut HeapMut<'_>,
    entries: Vec<(RawWord, RawWord, u32)>,
) -> Result<RawWord, CompatBuildErr> {
    if entries.is_empty() {
        return Ok(alloc_empty_hamt_raw(heap));
    }
    let mut work = vec![HamtBuildWork::Partition { entries, shift: 0 }];
    let mut built: Vec<RawWord> = Vec::new();
    while let Some(step) = work.pop() {
        match step {
            HamtBuildWork::Partition { entries, shift } => {
                if shift > 0
                    && entries.len() == 1
                    && let Some(&(k, v, _)) = entries.first()
                {
                    built.push(heap.alloc_cons(k, v));
                    continue;
                }
                if shift >= 35 {
                    let mut leaves = Vec::with_capacity(entries.len());
                    for (k, v, _) in entries {
                        leaves.push(heap.alloc_cons(k, v));
                    }
                    built.push(alloc_hamt_collision_in_heap(heap, &leaves));
                    continue;
                }
                let count_hint = entries.len() as u32;
                let mut buckets: [Vec<(RawWord, RawWord, u32)>; 32] =
                    core::array::from_fn(|_| Vec::new());
                for (k, v, h) in entries {
                    let b_idx = (h.unbounded_shr(shift) & 0x1F) as usize;
                    if let Some(b) = buckets.get_mut(b_idx) {
                        b.push((k, v, h));
                    }
                }
                let mut bitmap = 0u32;
                let mut non_empty = Vec::new();
                for (bit_idx, b) in buckets.into_iter().enumerate() {
                    if !b.is_empty() {
                        bitmap |= 1u32 << (bit_idx as u32);
                        non_empty.push(b);
                    }
                }
                work.push(HamtBuildWork::Assemble {
                    count_hint,
                    bitmap,
                    child_count: non_empty.len(),
                });
                for b in non_empty.into_iter().rev() {
                    work.push(HamtBuildWork::Partition {
                        entries: b,
                        shift: shift + 5,
                    });
                }
            }
            HamtBuildWork::Assemble {
                count_hint,
                bitmap,
                child_count,
            } => {
                let mut slots = vec![RawWord::nil(); child_count];
                for slot in slots.iter_mut().rev() {
                    *slot = built.pop().ok_or(CompatBuildErr::BadArg)?;
                }
                built.push(alloc_hamt_bitmap_in_heap(heap, count_hint, bitmap, &slots));
            }
        }
    }
    built.pop().ok_or(CompatBuildErr::BadArg)
}

fn build_map_from_unique_pairs(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    mut pairs: Vec<(RawWord, RawWord)>,
) -> Result<RawWord, CompatBuildErr> {
    if pairs.len() <= MAX_FLATMAP_ARITY {
        let all_imm = pairs.iter().all(|(k, _)| is_immediate_word(*k));
        if all_imm {
            return alloc_flatmap_pairs_raw(heap, &pairs).map_err(|e| match e {
                HeapErr::SystemLimit => CompatBuildErr::SystemLimit,
                _ => CompatBuildErr::BadArg,
            });
        }
        for i in 1..pairs.len() {
            let mut j = i;
            while j > 0 {
                let (Some(&(ka, _)), Some(&(kb, _))) = (pairs.get(j - 1), pairs.get(j)) else {
                    break;
                };
                if beam_cmp_in_heap_with_atom_table(heap, Some(atoms), ka, kb, true)
                    != Ordering::Greater
                {
                    break;
                }
                pairs.swap(j - 1, j);
                j -= 1;
            }
        }
        let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        let flags = 0u8;
        let any_ov_k = keys.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
        let total_k = 1 + keys.len();
        let top = heap.young_top;
        let kt_word = if !any_ov_k
            && let Some(end) = top.checked_add(total_k)
            && let Some(dst) = heap.young.get_mut(top..end)
            && let Some((hdr_slot, body_slots)) = dst.split_first_mut()
            && body_slots.len() == keys.len()
        {
            *hdr_slot = RawWord::key_tuple_header(keys.len(), flags);
            for (d, s) in body_slots.iter_mut().zip(keys.iter()) {
                *d = *s;
            }
            heap.young_top = end;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        } else {
            heap.overflow_mut().alloc_key_tuple(flags, &keys)
        };
        return alloc_flatmap_with_descriptor_raw(heap, flags, kt_word, &vals).map_err(
            |e| match e {
                HeapErr::SystemLimit => CompatBuildErr::SystemLimit,
                _ => CompatBuildErr::BadArg,
            },
        );
    }

    let mut hashed = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let h = hamt_key_hash_in_heap(heap, atoms, k).ok_or(CompatBuildErr::BadArg)?;
        hashed.push((k, v, h));
    }
    build_hamt_from_hashed_entries(heap, hashed)
}

fn map_put_in_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    map: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, CompatBuildErr> {
    if is_immediate_word(key) {
        let all_imm_canon = {
            let tail = heap
                .object_tail(map, TAG_BOXED)
                .ok_or(CompatBuildErr::BadMap)?;
            let hdr = tail.first().ok_or(CompatBuildErr::BadMap)?.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLATMAP => {
                    let arity = RawWord::header_payload(hdr);
                    if arity == 0 {
                        true
                    } else if let Some(&kt_word) = tail.get(1)
                        && let Some(kt_tail) = heap.object_tail(kt_word, TAG_BOXED)
                        && let Some(keys) = kt_tail.get(1..1 + arity)
                    {
                        keys.iter().all(|k| is_immediate_word(*k))
                            && keys
                                .array_windows::<2>()
                                .all(|[a, b]| a.immediate_key_cmp(*b).is_lt())
                    } else {
                        false
                    }
                }
                HDR_HAMT_NODE => collect_map_pairs_in_heap(heap, map)
                    .ok_or(CompatBuildErr::BadMap)?
                    .iter()
                    .all(|(k, _)| is_immediate_word(*k)),
                _ => return Err(CompatBuildErr::BadMap),
            }
        };
        if all_imm_canon {
            return map_put_raw(heap, map, key, val).map_err(|e| match e {
                HeapErr::BadMap => CompatBuildErr::BadMap,
                HeapErr::SystemLimit => CompatBuildErr::SystemLimit,
                _ => CompatBuildErr::BadArg,
            });
        }
    }

    let mut pairs = collect_map_pairs_in_heap(heap, map).ok_or(CompatBuildErr::BadMap)?;
    if let Some((_, existing_val)) = pairs
        .iter_mut()
        .find(|(k, _)| beam_eq_exact_in_heap(heap, *k, key))
    {
        *existing_val = val;
    } else {
        pairs.push((key, val));
    }
    build_map_from_unique_pairs(heap, atoms, pairs)
}

// ============================================================================
// Iterative Zero-Recursion Cross-Heap DAG Copy (`rehome`)
// ============================================================================

#[inline(always)]
fn src_node_key(w: RawWord) -> (u8, usize) {
    if let Some((orig, idx)) = w.as_overflow_ref() {
        (0x80 | (orig as u8), idx)
    } else {
        (w.ptr_space() as u8, w.ptr_index())
    }
}

enum HeapCopyWork {
    Visit(RawWord),
    BuildCons((u8, usize)),
    BuildCompound {
        ptr_tag: u64,
        key: (u8, usize),
        words: Vec<RawWord>,
        traced_start: usize,
        traced_end: usize,
    },
}

fn alloc_words_in_heap(heap: &mut HeapMut<'_>, ptr_tag: u64, words: &[RawWord]) -> RawWord {
    let any_ov = words.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let top = heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(words.len())
        && let Some(dst) = heap.young.get_mut(top..end)
        && dst.len() == words.len()
    {
        for (d, s) in dst.iter_mut().zip(words.iter()) {
            *d = *s;
        }
        heap.young_top = end;
        return RawWord::direct(ptr_tag, SPACE_YOUNG, top);
    }
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(words);
    RawWord::overflow_ref(ptr_tag, idx)
}

fn alloc_refc_header_in_heap(heap: &mut HeapMut<'_>, byte_len: usize, bin_id: u32) -> RawWord {
    let top = heap.young_top;
    if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
        && let Some((h, rest)) = dst.split_first_mut()
        && let Some(id_slot) = rest.first_mut()
    {
        *h = RawWord::refc_bin_header(byte_len);
        *id_slot = RawWord(bin_id as u64);
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_refc_bin(byte_len, bin_id)
}

fn copy_dag_between_heaps(
    src: &HeapMut<'_>,
    root: RawWord,
    dst: &mut HeapMut<'_>,
) -> Result<RawWord, CompatBuildErr> {
    if is_immediate_word(root) {
        return Ok(root);
    }
    let mut memo: HashMap<(u8, usize), RawWord> = HashMap::new();
    let mut work = vec![HeapCopyWork::Visit(root)];
    let mut results: Vec<RawWord> = Vec::new();

    while let Some(item) = work.pop() {
        match item {
            HeapCopyWork::Visit(w) => {
                if is_immediate_word(w) {
                    results.push(w);
                    continue;
                }
                let key = src_node_key(w);
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                    continue;
                }
                if is_cons_word(w) {
                    let pair = src
                        .object_tail(w, TAG_CONS)
                        .and_then(|s| s.get(..2))
                        .ok_or(CompatBuildErr::BadArg)?;
                    let &[head, tail] = pair else {
                        return Err(CompatBuildErr::BadArg);
                    };
                    work.push(HeapCopyWork::BuildCons(key));
                    work.push(HeapCopyWork::Visit(tail));
                    work.push(HeapCopyWork::Visit(head));
                    continue;
                }
                let ptr_tag = if is_tuple_word(w) {
                    TAG_TUPLE
                } else {
                    TAG_BOXED
                };
                let tail = src.object_tail(w, ptr_tag).ok_or(CompatBuildErr::BadArg)?;
                let hdr = tail.first().ok_or(CompatBuildErr::BadArg)?.0;
                if (hdr & HDR_SUBTAG_MASK) == HDR_REFC_BIN {
                    let byte_len = RawWord::header_payload(hdr);
                    let bin_id = tail.get(1).ok_or(CompatBuildErr::BadArg)?.0 as u32;
                    let slice = src
                        .bins
                        .get_slice(bin_id, byte_len)
                        .ok_or(CompatBuildErr::BadArg)?;
                    let shared = Arc::new(dreamvm_core_heap::region::alloc_tracked_bin_box(slice));
                    let dst_bin_id = dst.bins.alloc_shared_arc(shared);
                    dst.note_refc_bin_young(byte_len);
                    let out = alloc_refc_header_in_heap(dst, byte_len, dst_bin_id);
                    memo.insert(key, out);
                    results.push(out);
                    continue;
                }
                let layout = decode_layout_ext(hdr).ok_or(CompatBuildErr::BadArg)?;
                let obj_words = tail
                    .get(..layout.total_words)
                    .ok_or(CompatBuildErr::BadArg)?;
                if layout.traced_start == layout.traced_end {
                    let out = alloc_words_in_heap(dst, ptr_tag, obj_words);
                    memo.insert(key, out);
                    results.push(out);
                } else {
                    let words_vec = obj_words.to_vec();
                    let child_slice = obj_words
                        .get(layout.traced_start..layout.traced_end)
                        .ok_or(CompatBuildErr::BadArg)?;
                    work.push(HeapCopyWork::BuildCompound {
                        ptr_tag,
                        key,
                        words: words_vec,
                        traced_start: layout.traced_start,
                        traced_end: layout.traced_end,
                    });
                    for &child in child_slice.iter().rev() {
                        work.push(HeapCopyWork::Visit(child));
                    }
                }
            }
            HeapCopyWork::BuildCons(key) => {
                let tail = results.pop().ok_or(CompatBuildErr::BadArg)?;
                let head = results.pop().ok_or(CompatBuildErr::BadArg)?;
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                } else {
                    let out = dst.alloc_cons(head, tail);
                    memo.insert(key, out);
                    results.push(out);
                }
            }
            HeapCopyWork::BuildCompound {
                ptr_tag,
                key,
                mut words,
                traced_start,
                traced_end,
            } => {
                let count = traced_end.saturating_sub(traced_start);
                if results.len() < count {
                    return Err(CompatBuildErr::BadArg);
                }
                for idx in (traced_start..traced_end).rev() {
                    let child = results.pop().ok_or(CompatBuildErr::BadArg)?;
                    if let Some(slot) = words.get_mut(idx) {
                        *slot = child;
                    }
                }
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                } else {
                    let out = alloc_words_in_heap(dst, ptr_tag, &words);
                    memo.insert(key, out);
                    results.push(out);
                }
            }
        }
    }
    results.pop().ok_or(CompatBuildErr::BadArg)
}

// ============================================================================
// `erly-term-hash::TermSource` Over `HeapMut` (`TAG_OVERFLOW`-Safe)
// ============================================================================

struct CompatHashSource<'a, 'h> {
    heap: &'a HeapMut<'h>,
    atoms: &'a [String],
    root: RawWord,
}

impl<'a, 'h> TermSource<'a> for CompatHashSource<'a, 'h> {
    type Node = RawWord;

    fn root(&'a self) -> Self::Node {
        self.root
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        if let Some(i) = node.as_small() {
            return Ok(TermView::Integer(i));
        }
        if node.is_nil() {
            return Ok(TermView::Nil);
        }
        if node.0 == EMPTY_TUPLE_RAW {
            return Ok(TermView::Tuple { arity: 0 });
        }
        if let Some(atom_id) = node.as_atom() {
            let s = self
                .atoms
                .get(atom_id as usize)
                .ok_or(HashError::InvalidSource {
                    detail: "unknown atom id",
                })?;
            return Ok(TermView::Atom(s.as_bytes()));
        }
        if let Some((_, _, local_id)) = node.as_pid() {
            return Ok(TermView::Pid(local_id));
        }
        if let Some((local_id, _)) = node.as_port() {
            return Ok(TermView::Port(local_id as u64));
        }
        if is_cons_word(node) {
            let pair = self
                .heap
                .object_tail(node, TAG_CONS)
                .and_then(|s| s.get(..2))
                .ok_or(HashError::InvalidSource { detail: "bad cons" })?;
            let &[head, tail] = pair else {
                return Err(HashError::InvalidSource { detail: "bad cons" });
            };
            return Ok(TermView::Cons { head, tail });
        }
        if is_tuple_word(node) {
            let hdr = self
                .heap
                .object_tail(node, TAG_TUPLE)
                .and_then(|s| s.first())
                .ok_or(HashError::InvalidSource {
                    detail: "bad tuple",
                })?
                .0;
            return Ok(TermView::Tuple {
                arity: RawWord::header_payload(hdr),
            });
        }
        let s = self
            .heap
            .object_tail(node, TAG_BOXED)
            .ok_or(HashError::InvalidSource {
                detail: "bad boxed",
            })?;
        let hdr = s
            .first()
            .ok_or(HashError::InvalidSource {
                detail: "bad boxed",
            })?
            .0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_BIG_INT => {
                let len = RawWord::header_payload(hdr);
                let limbs = s.get(1..1 + len).ok_or(HashError::InvalidSource {
                    detail: "bad bigint",
                })?;
                let mut bytes = Vec::with_capacity(len * 8);
                for limb in limbs {
                    bytes.extend_from_slice(&limb.0.to_le_bytes());
                }
                while bytes.last() == Some(&0) {
                    bytes.pop();
                }
                Ok(TermView::BigInteger(BigInteger {
                    negative: RawWord::big_int_is_negative(hdr),
                    magnitude_le: Cow::Owned(bytes),
                }))
            }
            HDR_FLOAT => {
                let bits = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad float",
                    })?
                    .0;
                Ok(TermView::Float(f64::from_bits(bits)))
            }
            HDR_LOCAL_REF => {
                let id = s
                    .get(1)
                    .ok_or(HashError::InvalidSource { detail: "bad ref" })?
                    .0;
                Ok(TermView::Reference(id as u32))
            }
            HDR_COLD_HANDLE => {
                let slot_idx = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad handle",
                    })?
                    .0;
                Ok(TermView::Reference(slot_idx as u32))
            }
            HDR_EXTERNAL_ID => {
                let id = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad ext id",
                    })?
                    .0;
                match (hdr >> 7) & 0b11 {
                    0 => Ok(TermView::Pid(id as u32)),
                    1 => Ok(TermView::Port(id)),
                    2 => Ok(TermView::Reference(id as u32)),
                    _ => Err(HashError::UnsupportedTerm { kind: "ext_id" }),
                }
            }
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let pairs = collect_map_pairs_in_heap(self.heap, node)
                    .ok_or(HashError::InvalidSource { detail: "bad map" })?;
                Ok(TermView::Map { size: pairs.len() })
            }
            HDR_HEAP_BIN => {
                let len = RawWord::header_payload(hdr);
                let words = s
                    .get(1..1 + len.div_ceil(8))
                    .ok_or(HashError::InvalidSource {
                        detail: "bad heapbin",
                    })?;
                let bytes =
                    unpack_heap_bin_words(words, 0, len).ok_or(HashError::InvalidSource {
                        detail: "bad heapbin",
                    })?;
                Ok(TermView::BitString(HashBitString {
                    bytes: Cow::Owned(bytes),
                    bit_len: len * 8,
                }))
            }
            HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad refcbin",
                    })?
                    .0 as u32;
                let slice =
                    self.heap
                        .bins
                        .get_slice(bin_id, len)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad refcbin",
                        })?;
                Ok(TermView::Binary(slice))
            }
            HDR_SUB_BIN => {
                let sub = s.get(..4).ok_or(HashError::InvalidSource {
                    detail: "bad subbin",
                })?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                let orig = sub[1];
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                let total_bits = byte_len * 8 + (bit_len_rem as usize);
                let base_bit = byte_off * 8 + (bit_off_rem as usize);
                let out_bytes = total_bits.div_ceil(8);
                let mut packed = Vec::with_capacity(out_bytes);
                let mut pos = 0usize;
                while pos < total_bits {
                    let chunk = (total_bits - pos).min(8);
                    let mut acc = 0u8;
                    for b in 0..chunk {
                        let abs_bit = base_bit + pos + b;
                        let src_b = read_root_byte(self.heap, orig, abs_bit >> 3).ok_or(
                            HashError::InvalidSource {
                                detail: "bad subbin",
                            },
                        )?;
                        let bit = (src_b >> (7 - (abs_bit & 7))) & 1;
                        acc = (acc << 1) | bit;
                    }
                    packed.push(acc << (8 - chunk));
                    pos += chunk;
                }
                Ok(TermView::BitString(HashBitString {
                    bytes: Cow::Owned(packed),
                    bit_len: total_bits,
                }))
            }
            HDR_CLOSURE => {
                let flags = ((hdr >> 7) & 0xFF) as u8;
                let packed = s.get(1).map(|w| w.0).unwrap_or(0);
                if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                    let m_id = (packed >> 32) as usize;
                    let f_id = (packed as u32) as usize;
                    let arity = s.get(2).and_then(|w| w.as_small()).unwrap_or(0) as u32;
                    let m = self.atoms.get(m_id).map(|s| s.as_bytes()).unwrap_or(b"");
                    let f = self.atoms.get(f_id).map(|s| s.as_bytes()).unwrap_or(b"");
                    Ok(TermView::ExternalFun {
                        module: m,
                        function: f,
                        arity,
                    })
                } else {
                    let m_id = (packed as u32) as usize;
                    let lam_idx = (packed >> 32) as u32;
                    let m = self.atoms.get(m_id).map(|s| s.as_bytes()).unwrap_or(b"");
                    Ok(TermView::LocalFun {
                        module: m,
                        index: lam_idx,
                        old_uniq: 0,
                        env_len: RawWord::header_payload(hdr),
                    })
                }
            }
            _ => Err(HashError::UnsupportedTerm { kind: "internal" }),
        }
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let tail = self.heap.object_tail(node, TAG_TUPLE)?;
        let &hdr = tail.first()?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        if index >= RawWord::header_payload(hdr.0) {
            return None;
        }
        tail.get(1 + index).copied()
    }

    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        _size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        let pairs = collect_map_pairs_in_heap(self.heap, node)
            .ok_or(HashError::InvalidSource { detail: "bad map" })?;
        for (k, v) in pairs.into_iter().rev() {
            visit(k, v);
        }
        Ok(())
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let tail = self.heap.object_tail(node, TAG_BOXED)?;
        tail.get(2 + index).copied()
    }
}

/// Extension trait opening a [`CompatNativeCall`] directly from [`RegionOwner`] for unit/integration tests.
pub trait RegionOwnerCompatExt {
    fn with_compat_frame<R>(
        &mut self,
        atoms: &AtomTable,
        resources: ResourceTableRef<'_>,
        self_pid: Option<RawWord>,
        f: impl for<'call> FnOnce(&mut CompatNativeCall<'call>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)>;
}

impl RegionOwnerCompatExt for RegionOwner {
    fn with_compat_frame<R>(
        &mut self,
        atoms: &AtomTable,
        resources: ResourceTableRef<'_>,
        self_pid: Option<RawWord>,
        f: impl for<'call> FnOnce(&mut CompatNativeCall<'call>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)> {
        let old = self.old.get_mut(..self.old_top)?;
        let young_top = self.young_top;
        if young_top > self.young.len() {
            return None;
        }
        let heap = HeapMut {
            young: self.young.as_mut_slice(),
            young_top,
            old,
            lit: &self.lit,
            bins: &mut self.bins,
            bin_vheap_young: self.bin_vheap_young,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: self.needs_gc,
            overflow: None,
        };
        let frame = CompatCallFrame::new(heap, atoms, resources, self_pid, u32::MAX);
        let mut call = CompatNativeCall::new(&frame);
        let out = f(&mut call);
        let mut st = frame.state.borrow_mut();
        self.young_top = st.heap.young_top;
        self.bin_vheap_young = st.heap.bin_vheap_young;
        self.needs_gc = st.heap.needs_gc;
        let ov = st.heap.overflow.take();
        Some((out, ov))
    }
}
