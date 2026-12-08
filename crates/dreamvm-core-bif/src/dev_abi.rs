#![forbid(unsafe_code)]

//! Pure `#[repr(C)]` wire descriptors for same-pid reentrant `#[bif(typed)]`
//! functions loaded across `dreamvm dev` `cdylib` generations (`#![forbid(unsafe_code)]`).
//!
//! Every struct uses explicit C-compatible layout with zero Rust tuples, zero
//! borrowed string slices in step outputs, and integer-encoded enum discriminants
//! validated via `from_u32` across `extern "C"` boundaries.

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};
use core::ptr::{null, null_mut};

use dreamvm_core_heap::cold_resources::ColdKind;
use dreamvm_core_word::erly_bridge::{
    EXT_ID_KIND_PID, EXT_ID_KIND_PORT, EXT_ID_KIND_REF, EXT_REF_NODE_SLOT_MASK,
};
use dreamvm_core_word::{
    BIG_INT_FLAG_NEGATIVE, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_NATIVE_FUN,
    CLOSURE_FLAG_WIRE_FUN, ERR_SENTINEL_TAG, FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON,
    HAMT_COLLISION_BIT, HAMT_HEAD_BIT, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID,
    HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_MATCH_CTX,
    HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, IMM_ATOM_TAG,
    IMM_BYTE_MASK, IMM_CATCH_VAL_TAG, IMM_EMPTY_TUPLE_TAG, IMM_NIL_TAG, IMM_NON_VALUE_TAG,
    IMM_PID_TAG, IMM_PORT_TAG, NATIVE_REC_FLAG_EXPORTED, SPACE_DETACHED, SPACE_LITERAL, SPACE_MASK,
    SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_FORWARD, TAG_HEADER, TAG_IMM, TAG_MASK,
    TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
};

use std::sync::OnceLock;

use dreamvm_core_word::RawWord;

use crate::registry::{
    CoreBifEnv, CoreBifFn, PreparedReentrantBox, ReentrantBifSchedule, ReentrantStartErr,
};
use crate::{BifErr, BifVal};

/// Wire schema version for [`DevHostOps`] and the reentrant `dreamvm dev` C-ABI.
pub const DEV_ABI_SCHEMA_VERSION: u32 = 4;

/// Static UTF-8 slice descriptor passed across `#[repr(C)]` dev-reload ABI boundaries.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevStaticStr {
    /// Pointer to static UTF-8 bytes inside a pinned `cdylib` or host image,
    /// or null when representing an absent optional string.
    pub ptr: *const u8,
    /// Byte length of `ptr`.
    pub len: usize,
}

impl DevStaticStr {
    /// Wraps a `'static` string slice.
    #[inline]
    #[must_use]
    pub const fn from_static(s: &'static str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Returns a null/empty descriptor (`ptr: null(), len: 0`), representing
    /// `None` for optional static string fields such as `error_info_module`.
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            ptr: null(),
            len: 0,
        }
    }
}

/// Validated status code exchanged across `extern "C"` dev-reload callbacks.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevStatus {
    /// Operation succeeded.
    Ok = 0,
    /// Invalid argument or decode failure (`badarg`).
    BadArg = 1,
    /// Resource, quota, or pool limit reached (`system_limit`).
    SystemLimit = 2,
    /// Allocation failed (`out_of_memory`).
    OutOfMemory = 3,
    /// Operation is unsupported in this execution schedule or host mode.
    NotSupported = 4,
    /// Invocation or owning actor was cancelled.
    Cancelled = 5,
    /// Caught Rust panic on either side of the C-ABI boundary.
    Panicked = 6,
    /// Invalid state transition or null/unexpected handle.
    InvalidState = 7,
    /// Struct size, schema version, or discriminant mismatch across the boundary.
    AbiError = 8,
    /// Destination process name is not registered (`SendError::NotRegistered`).
    NotRegistered = 9,
}

impl DevStatus {
    /// Decodes a raw `u32` status code into [`DevStatus`].
    #[inline]
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Ok),
            1 => Some(Self::BadArg),
            2 => Some(Self::SystemLimit),
            3 => Some(Self::OutOfMemory),
            4 => Some(Self::NotSupported),
            5 => Some(Self::Cancelled),
            6 => Some(Self::Panicked),
            7 => Some(Self::InvalidState),
            8 => Some(Self::AbiError),
            9 => Some(Self::NotRegistered),
            _ => None,
        }
    }
}

/// Validated step discriminant emitted in [`DevStepOut::kind`].
///
/// Process message sending is synchronous via [`DevHostOps::send_sync`], so it
/// does not have a step variant here.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevStepKind {
    /// Async invocation is waiting on an external or registered [`DevWaker`].
    Pending = 0,
    /// Cooperative scheduler yield.
    Yield = 1,
    /// Invoke a BEAM MFA (`mod_atom:fun_atom` with `slab_a` argument list).
    ApplyBeam = 2,
    /// Perform a `$gen_call` (`slab_a` dest, `slab_b` request, optional `aux_u64` timeout).
    CallGen = 3,
    /// Sleep for `aux_u64` milliseconds on the caller's virtual or real clock.
    Sleep = 4,
    /// Look up process dictionary key in `slab_a`.
    PdictGet = 5,
    /// Update process dictionary key in `slab_a` with value in `slab_b`.
    PdictPut = 6,
    /// Invocation completed normally with encoded return term in `slab_a`.
    Done = 7,
    /// Invocation raised a BEAM exception (`slab_a` reason, optional `slab_b` stacktrace).
    Raised = 8,
    /// Caught Rust panic inside leaf code (`slab_a` UTF-8 message binary).
    Panicked = 9,
    /// Fast BIF error sentinel (`flags` holds raw `BifErr` code).
    BifError = 10,
}

impl DevStepKind {
    /// Decodes a raw `u32` discriminant into [`DevStepKind`].
    #[inline]
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Pending),
            1 => Some(Self::Yield),
            2 => Some(Self::ApplyBeam),
            3 => Some(Self::CallGen),
            4 => Some(Self::Sleep),
            5 => Some(Self::PdictGet),
            6 => Some(Self::PdictPut),
            7 => Some(Self::Done),
            8 => Some(Self::Raised),
            9 => Some(Self::Panicked),
            10 => Some(Self::BifError),
            _ => None,
        }
    }
}

/// Validated resume discriminant supplied in [`DevResumeIn::kind`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevResumeKind {
    /// Initial poll or waker-triggered re-poll.
    Poll = 0,
    /// Nested BEAM `apply` returned a value in `payload_a`.
    ApplyReturned = 1,
    /// Nested BEAM `apply` raised `(exc_class_atom, payload_a, payload_b)`.
    ApplyRaised = 2,
    /// `$gen_call` received a reply term in `payload_a`.
    CallReplied = 3,
    /// `$gen_call` target terminated with reason in `payload_a`.
    CallDown = 4,
    /// `$gen_call` timed out.
    CallTimeout = 5,
    /// Requested `Sleep` timer expired.
    SleepFired = 6,
    /// `PdictGet` or `PdictPut` returned a stored value in `payload_a`.
    PdictValue = 7,
    /// `PdictGet` or `PdictPut` found no prior entry for the key.
    PdictAbsent = 8,
    /// Invocation or owning actor was cancelled.
    Cancelled = 9,
}

impl DevResumeKind {
    /// Decodes a raw `u32` discriminant into [`DevResumeKind`].
    #[inline]
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Poll),
            1 => Some(Self::ApplyReturned),
            2 => Some(Self::ApplyRaised),
            3 => Some(Self::CallReplied),
            4 => Some(Self::CallDown),
            5 => Some(Self::CallTimeout),
            6 => Some(Self::SleepFired),
            7 => Some(Self::PdictValue),
            8 => Some(Self::PdictAbsent),
            9 => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// Borrowed descriptor for one off-heap or resource-backed binary slot in a [`DevSlabView`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevBinView {
    /// Pointer to the binary payload bytes (may be null when `len == 0`).
    pub ptr: *const u8,
    /// Byte length of the binary payload.
    pub len: usize,
    /// Backing cold-resource slot index for NIF resource binaries (`0` if plain `TrackedBinBox`).
    pub resource_slot: u32,
    /// Backing cold-resource generation counter.
    pub resource_gen: u32,
    /// Encoded `ColdKind` byte for resource-backed binaries (`0` if none).
    pub resource_kind: u8,
    /// Explicit zero padding for deterministic C-ABI alignment.
    pub _pad: [u8; 7],
    /// Optional opaque pointer to a host `TrackedBinBox` for zero-copy retention.
    pub tracked_bin_opaque: *const c_void,
}

/// Descriptor for one cold-resource handle referenced by a [`DevSlabView`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevColdEntry {
    /// Slot index in the host `SharedColdResourceTable`.
    pub slot_idx: u32,
    /// Generation counter verifying slot liveness.
    pub generation: u32,
    /// Encoded `ColdKind` discriminant byte.
    pub kind: u8,
    /// Explicit zero padding for deterministic C-ABI alignment.
    pub _pad: [u8; 7],
}

/// Borrowed view over a `SPACE_DETACHED` term slab crossing the C-ABI boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevSlabView {
    /// Host `SharedColdResourceTable` identity preventing cross-VM handle mixups.
    pub vm_table_id: u64,
    /// Root `RawWord` bits (`SPACE_DETACHED` relative offsets when boxed/cons/tuple).
    pub root_raw: u64,
    /// Pointer to the detached `RawWord` buffer (null when `words_len == 0`).
    pub words_ptr: *const u64,
    /// Number of `u64` words at `words_ptr`.
    pub words_len: usize,
    /// Pointer to off-heap binary descriptors (null when `bins_len == 0`).
    pub bins_ptr: *const DevBinView,
    /// Number of [`DevBinView`] entries at `bins_ptr`.
    pub bins_len: usize,
    /// Pointer to cold-resource custody descriptors (null when `cold_len == 0`).
    pub cold_ptr: *const DevColdEntry,
    /// Number of [`DevColdEntry`] entries at `cold_ptr`.
    pub cold_len: usize,
}

impl DevSlabView {
    /// Returns an empty zeroed slab view.
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            vm_table_id: 0,
            root_raw: 0,
            words_ptr: null(),
            words_len: 0,
            bins_ptr: null(),
            bins_len: 0,
            cold_ptr: null(),
            cold_len: 0,
        }
    }
}

/// Owned detached term slab destroyed exclusively by its creator via `free_fn`.
#[repr(C)]
#[derive(Debug)]
pub struct DevOwnedSlab {
    /// Opaque allocation handle passed to `free_fn` (null when empty).
    pub opaque: *mut c_void,
    /// Creator-side destructor called with `opaque` (`None` when empty).
    pub free_fn: Option<extern "C" fn(*mut c_void)>,
    /// Borrowed view valid until `free_fn(opaque)` is invoked.
    pub view: DevSlabView,
}

impl DevOwnedSlab {
    /// Returns an empty owned slab carrying no allocation (`free_fn: None`).
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            opaque: null_mut(),
            free_fn: None,
            view: DevSlabView::empty(),
        }
    }
}

/// Thread-safe C-ABI waker bridge decoupled from call-scoped `host_ctx`.
#[repr(C)]
#[derive(Debug)]
pub struct DevWaker {
    /// Opaque thread-safe waker state (null when absent).
    pub data: *mut c_void,
    /// Triggers the underlying `Waker` by reference without consuming `data`.
    pub wake_fn: Option<extern "C" fn(*mut c_void)>,
    /// Clones `data` into an independent owned [`DevWaker`].
    pub clone_fn: Option<extern "C" fn(*mut c_void) -> DevWaker>,
    /// Drops `data` when the [`DevWaker`] is destroyed.
    pub drop_fn: Option<extern "C" fn(*mut c_void)>,
}

impl DevWaker {
    /// Returns an empty null waker (`data: null_mut()`, all callbacks `None`).
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            data: null_mut(),
            wake_fn: None,
            clone_fn: None,
            drop_fn: None,
        }
    }
}

/// Call-scoped host callback table passed to `start_fn` and `resume_fn`.
///
/// Pointers to `DevHostOps` are strictly scoped to the active C-ABI call and
/// must never be retained after returning across the boundary.
#[repr(C)]
pub struct DevHostOps {
    /// `size_of::<DevHostOps>()` checked by the leaf before dereferencing trailing fields.
    pub struct_size: usize,
    /// [`DEV_ABI_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Generation assigned to the invoking leaf `cdylib`.
    pub dylib_gen: u32,
    /// Host `SharedColdResourceTable` identity for this VM.
    pub vm_table_id: u64,
    /// Calling actor's raw `Pid` word.
    pub caller_pid_raw: u64,
    /// Opaque call-scoped host context passed as the first argument to every callback.
    pub host_ctx: *mut c_void,
    /// Returns `*const AtomTable` under the same-`rustc` pinned ABI stamp.
    pub host_atoms_ptr: extern "C" fn(*mut c_void) -> *const c_void,
    /// Returns `*const NodeIdentityTable` (or null if unattached).
    pub host_nodes_ptr: extern "C" fn(*mut c_void) -> *const c_void,
    /// Returns `*const SharedColdResourceTable` under the same-`rustc` pinned ABI stamp.
    pub host_resources_ptr: extern "C" fn(*mut c_void) -> *const c_void,
    /// Clones the calling `Pid`'s `CoreResourceOwner` into a host-owned boxed handle
    /// released via `drop_owner`.
    pub clone_owner: extern "C" fn(*mut c_void) -> *mut c_void,
    /// Frees an owned `CoreResourceOwner` handle returned by `clone_owner`.
    pub drop_owner: extern "C" fn(*mut c_void),
    /// Interns UTF-8 atom bytes in the host `AtomTable`, returning its atom id (`u32::MAX` on error).
    ///
    /// # Safety
    ///
    /// `ptr` must be valid for reads of `len` contiguous bytes for the duration of the call
    /// (or null when `len == 0`).
    pub intern_atom: unsafe extern "C" fn(*mut c_void, ptr: *const u8, len: usize) -> u32,
    /// Copies `view` into a host-owned [`DevOwnedSlab`] written to `out_slab`,
    /// retaining cold-resource custody and charging the active isolate quota account.
    ///
    /// Returns a [`DevStatus`] code (`u32`): `Ok` on success, `SystemLimit` / `OutOfMemory`
    /// on quota or allocation failure, `BadArg` / `AbiError` on invalid input, or `Panicked`
    /// if a host panic was caught.
    ///
    /// # Safety
    ///
    /// Every non-empty slice descriptor in `view` must point to live readable memory for the
    /// duration of the call, and `out_slab` must be writable for [`DevOwnedSlab`] when non-null.
    pub alloc_slab: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        view: DevSlabView,
        out_slab: *mut DevOwnedSlab,
    ) -> u32,
    /// Frees a host-owned [`DevOwnedSlab`].
    pub free_slab: extern "C" fn(*mut c_void, slab: DevOwnedSlab),
    /// Returns `true` when the invocation or owning actor has been cancelled.
    pub is_cancelled: extern "C" fn(*mut c_void) -> bool,
    /// Sends host-owned `msg` to host-owned `dest` synchronously (taking ownership of both
    /// [`DevOwnedSlab`] handles on all paths), returning a [`DevStatus`] code (`u32`),
    /// including [`DevStatus::NotRegistered`] when a named destination is unregistered.
    pub send_sync: extern "C" fn(*mut c_void, dest: DevOwnedSlab, msg: DevOwnedSlab) -> u32,
    /// Synchronous blocking BEAM `apply` for `Thread` schedule invocations (takes ownership of
    /// `args_list`). Returns a [`DevStepOut`] with `mod_atom = DevStatus as u32`,
    /// `kind = DevResumeKind as u32`, `flags = exc_class_atom`, and host-owned `slab_a`/`slab_b`.
    pub thread_apply: extern "C" fn(
        host_ctx: *mut c_void,
        mod_atom: u32,
        fun_atom: u32,
        args_list: DevOwnedSlab,
        catch_exc: bool,
    ) -> DevStepOut,
    /// Synchronous blocking `$gen_call` for `Thread` schedule invocations (takes ownership of
    /// `dest` and `req`). Returns a [`DevStepOut`] with `mod_atom = DevStatus as u32`,
    /// `kind = DevResumeKind as u32`, and host-owned `slab_a`.
    pub thread_call_gen: extern "C" fn(
        host_ctx: *mut c_void,
        dest: DevOwnedSlab,
        req: DevOwnedSlab,
        has_timeout: bool,
        timeout_ms: u64,
    ) -> DevStepOut,
    /// Synchronous cancellable sleep for `Thread` schedule invocations.
    pub thread_sleep: extern "C" fn(host_ctx: *mut c_void, delay_ms: u64) -> u32,
    /// Synchronous process-dictionary lookup for `Thread` schedule invocations (takes ownership
    /// of `key`). Returns a [`DevStepOut`] with `mod_atom = DevStatus as u32`,
    /// `kind = PdictValue | PdictAbsent`, and host-owned `slab_a` when present.
    pub thread_pdict_get: extern "C" fn(host_ctx: *mut c_void, key: DevOwnedSlab) -> DevStepOut,
    /// Synchronous process-dictionary update for `Thread` schedule invocations (takes ownership
    /// of `key` and `val`). Returns a [`DevStepOut`] with `mod_atom = DevStatus as u32`,
    /// `kind = PdictValue | PdictAbsent`, and host-owned `slab_a` when a prior value existed.
    pub thread_pdict_put:
        extern "C" fn(host_ctx: *mut c_void, key: DevOwnedSlab, val: DevOwnedSlab) -> DevStepOut,
}

/// How the host hands call arguments to a leaf's [`DevStartFn`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevStartMode {
    /// Every argument is copied into a detached [`DevSlabView`] first.
    DetachedSlabs = 0,
    /// The leaf reads the caller's heap in place through [`DevTurnView`], so
    /// an argument field it never projects is neither copied nor charged.
    ScopedTurn = 1,
}

impl DevStartMode {
    /// Decodes a raw `u8` discriminant into [`DevStartMode`].
    #[inline]
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::DetachedSlabs),
            1 => Some(Self::ScopedTurn),
            _ => None,
        }
    }
}

/// Borrowed view of the calling process's heap for a [`DevStartMode::ScopedTurn`] start.
///
/// Valid only until [`DevStartFn`] returns: the caller's heap may move or be
/// written as soon as the leaf yields control.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevTurnView {
    /// Live young-generation words.
    pub young_ptr: *const u64,
    /// Number of words at `young_ptr`.
    pub young_len: usize,
    /// Old-generation words.
    pub old_ptr: *const u64,
    /// Number of words at `old_ptr`.
    pub old_len: usize,
    /// Literal-pool words.
    pub lit_ptr: *const u64,
    /// Number of words at `lit_ptr`.
    pub lit_len: usize,
    /// Words spilled past the young generation during this turn.
    pub overflow_ptr: *const u64,
    /// Number of words at `overflow_ptr`.
    pub overflow_len: usize,
    /// `*const OffHeapBinTable` under the same-`rustc` pinned ABI stamp.
    pub bins_ptr: *const c_void,
    /// Raw argument words, pointing into the spaces above.
    pub args_ptr: *const u64,
    /// Number of words at `args_ptr`.
    pub args_len: usize,
}

impl DevTurnView {
    /// Returns a null view, passed to [`DevStartMode::DetachedSlabs`] starts.
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            young_ptr: null(),
            young_len: 0,
            old_ptr: null(),
            old_len: 0,
            lit_ptr: null(),
            lit_len: 0,
            overflow_ptr: null(),
            overflow_len: 0,
            bins_ptr: null(),
            args_ptr: null(),
            args_len: 0,
        }
    }

    /// Word slices as `[young, old, lit, overflow, args]`.
    #[inline]
    #[must_use]
    pub const fn word_slices(&self) -> [(*const u64, usize); 5] {
        [
            (self.young_ptr, self.young_len),
            (self.old_ptr, self.old_len),
            (self.lit_ptr, self.lit_len),
            (self.overflow_ptr, self.overflow_len),
            (self.args_ptr, self.args_len),
        ]
    }
}

/// Borrowed input environment passed to [`DevStartFn`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevStartEnv {
    /// `size_of::<DevStartEnv>()`.
    pub struct_size: usize,
    /// Pointer to `args_len` call-scoped argument slab views.
    pub args_ptr: *const DevSlabView,
    /// Number of decoded BEAM arguments at `args_ptr`.
    pub args_len: usize,
    /// Call-scoped pointer to the host callback table.
    pub host: *const DevHostOps,
    /// Caller-heap view for [`DevStartMode::ScopedTurn`]; null otherwise.
    pub turn: DevTurnView,
}

/// Result returned from [`DevStartFn`].
///
/// Ownership of `state` transfers to the host only when `status == DevStatus::Ok as u32`
/// and `!state.is_null()`.
#[repr(C)]
#[derive(Debug)]
pub struct DevStartOut {
    /// Raw [`DevStatus`] discriminant validated via [`DevStatus::from_u32`].
    pub status: u32,
    /// Raw [`BifErr`] subcode when returning a fast BIF error.
    pub bif_err_code: u8,
    /// Explicit zero padding for deterministic C-ABI alignment.
    pub _pad: [u8; 3],
    /// Opaque leaf-owned invocation state pointer released via [`DevDropFn`].
    pub state: *mut c_void,
    /// Optional detail slab (for example, UTF-8 panic message binary when panicked).
    pub detail: DevOwnedSlab,
}

/// Resume event supplied to [`DevResumeFn`].
#[repr(C)]
#[derive(Debug)]
pub struct DevResumeIn {
    /// `size_of::<DevResumeIn>()`.
    pub struct_size: usize,
    /// Raw [`DevResumeKind`] discriminant validated via [`DevResumeKind::from_u32`].
    pub kind: u32,
    /// Exception class atom id when `kind == DevResumeKind::ApplyRaised as u32`.
    pub exc_class_atom: u32,
    /// Primary event payload slab (borrowed for the duration of `resume_fn`).
    pub payload_a: DevSlabView,
    /// Secondary event payload slab (for example, symbolic stacktrace on `ApplyRaised`).
    pub payload_b: DevSlabView,
    /// Optional async waker bridge (empty for `Fiber` and `Thread`).
    pub waker: DevWaker,
}

/// Step output returned by [`DevResumeFn`], containing zero borrowed string pointers.
#[repr(C)]
#[derive(Debug)]
pub struct DevStepOut {
    /// Raw [`DevStepKind`] discriminant validated via [`DevStepKind::from_u32`].
    pub kind: u32,
    /// Step-specific flag bits (e.g. `has_timeout`, exception class atom, or `BifErr` code).
    pub flags: u32,
    /// Interned module atom id for `ApplyBeam`.
    pub mod_atom: u32,
    /// Interned function atom id for `ApplyBeam`.
    pub fun_atom: u32,
    /// Auxiliary scalar operand (e.g. `timeout_ms`, `delay_ms`, or stacktrace-present flag).
    pub aux_u64: u64,
    /// Primary owned output slab.
    pub slab_a: DevOwnedSlab,
    /// Secondary owned output slab.
    pub slab_b: DevOwnedSlab,
}

/// Leaf entry point decoding call arguments once and constructing opaque invocation state.
///
/// # Safety
///
/// When non-null, `env` must point to a valid call-scoped [`DevStartEnv`] whose `args_ptr`
/// slice descriptors and `host` [`DevHostOps`] table are live and conform to the verified ABI stamp.
pub type DevStartFn = unsafe extern "C" fn(*mut DevStartEnv) -> DevStartOut;

/// Leaf entry point advancing an active invocation state by one step.
///
/// # Safety
///
/// When non-null, `ops` must point to a valid call-scoped [`DevHostOps`] matching the verified
/// ABI stamp, and non-empty [`DevSlabView`] descriptors inside `input` must point to live memory.
pub type DevResumeFn =
    unsafe extern "C" fn(*mut c_void, DevResumeIn, *const DevHostOps) -> DevStepOut;

/// Leaf destructor freeing an invocation state handle token and returning a [`DevStatus`] (`u32`).
pub type DevDropFn = extern "C" fn(*mut c_void) -> u32;

/// Pure `#[repr(C)]` registration descriptor submitted for a dev-reloaded reentrant BIF.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DevReentrantBifRegistration {
    /// `size_of::<DevReentrantBifRegistration>()` validated via prefix read before dereference.
    pub struct_size: usize,
    /// BEAM module name.
    pub module: DevStaticStr,
    /// BEAM function name.
    pub function: DevStaticStr,
    /// BEAM arity (excluding the leading branded context parameter).
    pub arity: u32,
    /// Declared base reduction cost (`1` when defaulted).
    pub base_cost: u32,
    /// Encoded [`ReentrantBifSchedule`] discriminant (`0 = Async`, `1 = Fiber`, `2 = Thread`).
    pub schedule: u8,
    /// Whether BEAM resolves this entry via external MFA lookup (`true`) or private NIF stub (`false`).
    pub is_public: bool,
    /// Encoded [`DevStartMode`] discriminant.
    pub start_mode: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 1],
    /// Optional `error_info` companion module name (`ptr.is_null()` encodes `None`).
    pub error_info_module: DevStaticStr,
    /// Declaring Cargo package name.
    pub native_impl: DevStaticStr,
    /// Declaring Rust module path.
    pub origin: DevStaticStr,
    /// One-shot decode and state constructor trampoline.
    pub start_fn: DevStartFn,
    /// Step/resume trampoline.
    pub resume_fn: DevResumeFn,
    /// State destructor trampoline.
    pub drop_fn: DevDropFn,
}

/// `Sync` link-time `inventory` factory building a [`DevReentrantBifRegistration`]
/// without storing raw pointers inside `static` items.
#[derive(Clone, Copy)]
pub struct DevReentrantBifFactory {
    /// Constructs the `#[repr(C)]` registration descriptor for one reentrant BIF.
    pub build: fn() -> DevReentrantBifRegistration,
}

inventory::collect!(DevReentrantBifFactory);

const fn assert_sync<T: Sync>() {}
const _: () = assert_sync::<DevReentrantBifFactory>();

/// `dreamvm_liveview` callback that may suspend its Phoenix process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevLiveViewCallback {
    /// `dreamvm_liveview:mount/6`.
    Mount = 0,
    /// `dreamvm_liveview:handle_event/4`.
    HandleEvent = 1,
    /// `dreamvm_liveview:handle_info/3`.
    HandleInfo = 2,
    /// `dreamvm_liveview:handle_params/5`.
    HandleParams = 3,
}

impl DevLiveViewCallback {
    /// Every callback, in [`DevLiveViewProvider::lifecycle`] order.
    pub const ALL: [Self; 4] = [
        Self::Mount,
        Self::HandleEvent,
        Self::HandleInfo,
        Self::HandleParams,
    ];

    /// BEAM function name and arity.
    #[must_use]
    pub const fn name_arity(self) -> (&'static str, u32) {
        match self {
            Self::Mount => ("mount", 6),
            Self::HandleEvent => ("handle_event", 4),
            Self::HandleInfo => ("handle_info", 3),
            Self::HandleParams => ("handle_params", 5),
        }
    }
}

/// Name of a LiveView compiled into the host executable. A loaded leaf crate
/// may not register the same name.
#[derive(Clone, Copy)]
pub struct HostStaticLiveViewName {
    /// Registered view name.
    pub name: &'static str,
}

inventory::collect!(HostStaticLiveViewName);

/// One LiveView registered by a leaf crate.
#[derive(Clone, Copy)]
pub struct DevLiveViewSpec {
    /// Registered view name.
    pub name: &'static str,
    /// Phoenix fingerprint of the view's static template segments.
    pub fingerprint: fn() -> u64,
}

inventory::collect!(DevLiveViewSpec);

/// Entry points of the `dreamvm-liveview` copy linked into one leaf crate.
/// They serve every view that crate registers.
#[derive(Clone, Copy)]
pub struct DevLiveViewProvider {
    /// `template/1`.
    pub template: CoreBifFn,
    /// `render_dynamics/3`.
    pub render_dynamics: CoreBifFn,
    /// Suspendable callbacks in [`DevLiveViewCallback::ALL`] order. Each takes
    /// one argument past its BEAM arity: the render generation the host
    /// selected, which it returns with its result.
    pub lifecycle: [DevReentrantBifRegistration; 4],
}

/// `Sync` link-time factory for a leaf's [`DevLiveViewProvider`].
#[derive(Clone, Copy)]
pub struct DevLiveViewProviderFactory {
    /// Builds the provider.
    pub build: fn() -> DevLiveViewProvider,
}

inventory::collect!(DevLiveViewProviderFactory);

/// Host entry points serving views that loaded leaf crates registered.
pub struct LiveViewRouter {
    /// Whether the calling VM has dev reload enabled.
    pub enabled: fn(env: &CoreBifEnv<'_, '_, '_>) -> bool,
    /// `template/1`.
    pub template: CoreBifFn,
    /// `template_paired/2`.
    pub template_paired: CoreBifFn,
    /// `render_dynamics/3`.
    pub render_dynamics: CoreBifFn,
    /// `render_dynamics_paired/4`.
    pub render_dynamics_paired: CoreBifFn,
    /// Starts one suspendable callback.
    pub start: for<'ctx, 'call, 'vm> fn(
        callback: DevLiveViewCallback,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
        caller_pid: RawWord,
    ) -> Result<PreparedReentrantBox, ReentrantStartErr>,
}

static LIVEVIEW_ROUTER: OnceLock<&'static LiveViewRouter> = OnceLock::new();

/// Returns the router once a leaf crate has registered a view, if the calling
/// VM has dev reload enabled. A host that links `dreamvm-liveview` itself asks
/// it for names it does not know.
#[must_use]
pub fn liveview_router(env: &CoreBifEnv<'_, '_, '_>) -> Option<&'static LiveViewRouter> {
    LIVEVIEW_ROUTER
        .get()
        .copied()
        .filter(|router| (router.enabled)(env))
}

/// Installs the process's router. Later calls have no effect.
pub fn install_liveview_router(router: &'static LiveViewRouter) {
    let _ = LIVEVIEW_ROUTER.set(router);
}

/// Number of `u64` words returned by [`dev_abi_layout_words`] (`<= 128`, fits one 1024-byte BLAKE3 chunk).
pub const DEV_ABI_LAYOUT_WORD_COUNT: usize = 126;

/// Number of `u64` words returned by [`dev_abi_constants_words`] (`<= 128`, fits one 1024-byte BLAKE3 chunk).
pub const DEV_ABI_CONSTANTS_WORD_COUNT: usize = 109;

const _: () = assert!(
    DEV_ABI_LAYOUT_WORD_COUNT * size_of::<u64>() <= 1024,
    "dev_abi_layout_words must fit in a single 1024-byte BLAKE3 chunk"
);
const _: () = assert!(
    DEV_ABI_CONSTANTS_WORD_COUNT * size_of::<u64>() <= 1024,
    "dev_abi_constants_words must fit in a single 1024-byte BLAKE3 chunk"
);

/// Compile-time snapshot of `size_of`, `align_of`, and `offset_of!` for every
/// `#[repr(C)]` type in `dev_abi`, and of [`CoreBifEnv`]'s size, suitable for single-chunk BLAKE3 hashing in `AbiStamp`.
#[must_use]
pub const fn dev_abi_layout_words() -> [u64; DEV_ABI_LAYOUT_WORD_COUNT] {
    [
        // DevStaticStr (4)
        size_of::<DevStaticStr>() as u64,
        align_of::<DevStaticStr>() as u64,
        offset_of!(DevStaticStr, ptr) as u64,
        offset_of!(DevStaticStr, len) as u64,
        // DevBinView (8)
        size_of::<DevBinView>() as u64,
        align_of::<DevBinView>() as u64,
        offset_of!(DevBinView, ptr) as u64,
        offset_of!(DevBinView, len) as u64,
        offset_of!(DevBinView, resource_slot) as u64,
        offset_of!(DevBinView, resource_gen) as u64,
        offset_of!(DevBinView, resource_kind) as u64,
        offset_of!(DevBinView, _pad) as u64,
        offset_of!(DevBinView, tracked_bin_opaque) as u64,
        // DevColdEntry (6)
        size_of::<DevColdEntry>() as u64,
        align_of::<DevColdEntry>() as u64,
        offset_of!(DevColdEntry, slot_idx) as u64,
        offset_of!(DevColdEntry, generation) as u64,
        offset_of!(DevColdEntry, kind) as u64,
        offset_of!(DevColdEntry, _pad) as u64,
        // DevSlabView (10)
        size_of::<DevSlabView>() as u64,
        align_of::<DevSlabView>() as u64,
        offset_of!(DevSlabView, vm_table_id) as u64,
        offset_of!(DevSlabView, root_raw) as u64,
        offset_of!(DevSlabView, words_ptr) as u64,
        offset_of!(DevSlabView, words_len) as u64,
        offset_of!(DevSlabView, bins_ptr) as u64,
        offset_of!(DevSlabView, bins_len) as u64,
        offset_of!(DevSlabView, cold_ptr) as u64,
        offset_of!(DevSlabView, cold_len) as u64,
        // DevOwnedSlab (5)
        size_of::<DevOwnedSlab>() as u64,
        align_of::<DevOwnedSlab>() as u64,
        offset_of!(DevOwnedSlab, opaque) as u64,
        offset_of!(DevOwnedSlab, free_fn) as u64,
        offset_of!(DevOwnedSlab, view) as u64,
        // DevWaker (6)
        size_of::<DevWaker>() as u64,
        align_of::<DevWaker>() as u64,
        offset_of!(DevWaker, data) as u64,
        offset_of!(DevWaker, wake_fn) as u64,
        offset_of!(DevWaker, clone_fn) as u64,
        offset_of!(DevWaker, drop_fn) as u64,
        // DevHostOps (23)
        size_of::<DevHostOps>() as u64,
        align_of::<DevHostOps>() as u64,
        offset_of!(DevHostOps, struct_size) as u64,
        offset_of!(DevHostOps, schema_version) as u64,
        offset_of!(DevHostOps, dylib_gen) as u64,
        offset_of!(DevHostOps, vm_table_id) as u64,
        offset_of!(DevHostOps, caller_pid_raw) as u64,
        offset_of!(DevHostOps, host_ctx) as u64,
        offset_of!(DevHostOps, host_atoms_ptr) as u64,
        offset_of!(DevHostOps, host_nodes_ptr) as u64,
        offset_of!(DevHostOps, host_resources_ptr) as u64,
        offset_of!(DevHostOps, clone_owner) as u64,
        offset_of!(DevHostOps, drop_owner) as u64,
        offset_of!(DevHostOps, intern_atom) as u64,
        offset_of!(DevHostOps, alloc_slab) as u64,
        offset_of!(DevHostOps, free_slab) as u64,
        offset_of!(DevHostOps, is_cancelled) as u64,
        offset_of!(DevHostOps, send_sync) as u64,
        offset_of!(DevHostOps, thread_apply) as u64,
        offset_of!(DevHostOps, thread_call_gen) as u64,
        offset_of!(DevHostOps, thread_sleep) as u64,
        offset_of!(DevHostOps, thread_pdict_get) as u64,
        offset_of!(DevHostOps, thread_pdict_put) as u64,
        // DevTurnView (13)
        size_of::<DevTurnView>() as u64,
        align_of::<DevTurnView>() as u64,
        offset_of!(DevTurnView, young_ptr) as u64,
        offset_of!(DevTurnView, young_len) as u64,
        offset_of!(DevTurnView, old_ptr) as u64,
        offset_of!(DevTurnView, old_len) as u64,
        offset_of!(DevTurnView, lit_ptr) as u64,
        offset_of!(DevTurnView, lit_len) as u64,
        offset_of!(DevTurnView, overflow_ptr) as u64,
        offset_of!(DevTurnView, overflow_len) as u64,
        offset_of!(DevTurnView, bins_ptr) as u64,
        offset_of!(DevTurnView, args_ptr) as u64,
        offset_of!(DevTurnView, args_len) as u64,
        // DevStartEnv (7)
        size_of::<DevStartEnv>() as u64,
        align_of::<DevStartEnv>() as u64,
        offset_of!(DevStartEnv, struct_size) as u64,
        offset_of!(DevStartEnv, args_ptr) as u64,
        offset_of!(DevStartEnv, args_len) as u64,
        offset_of!(DevStartEnv, host) as u64,
        offset_of!(DevStartEnv, turn) as u64,
        // DevStartOut (6)
        size_of::<DevStartOut>() as u64,
        align_of::<DevStartOut>() as u64,
        offset_of!(DevStartOut, status) as u64,
        offset_of!(DevStartOut, bif_err_code) as u64,
        offset_of!(DevStartOut, _pad) as u64,
        offset_of!(DevStartOut, state) as u64,
        offset_of!(DevStartOut, detail) as u64,
        // DevResumeIn (8)
        size_of::<DevResumeIn>() as u64,
        align_of::<DevResumeIn>() as u64,
        offset_of!(DevResumeIn, struct_size) as u64,
        offset_of!(DevResumeIn, kind) as u64,
        offset_of!(DevResumeIn, exc_class_atom) as u64,
        offset_of!(DevResumeIn, payload_a) as u64,
        offset_of!(DevResumeIn, payload_b) as u64,
        offset_of!(DevResumeIn, waker) as u64,
        // DevStepOut (9)
        size_of::<DevStepOut>() as u64,
        align_of::<DevStepOut>() as u64,
        offset_of!(DevStepOut, kind) as u64,
        offset_of!(DevStepOut, flags) as u64,
        offset_of!(DevStepOut, mod_atom) as u64,
        offset_of!(DevStepOut, fun_atom) as u64,
        offset_of!(DevStepOut, aux_u64) as u64,
        offset_of!(DevStepOut, slab_a) as u64,
        offset_of!(DevStepOut, slab_b) as u64,
        // DevReentrantBifRegistration (17)
        size_of::<DevReentrantBifRegistration>() as u64,
        align_of::<DevReentrantBifRegistration>() as u64,
        offset_of!(DevReentrantBifRegistration, struct_size) as u64,
        offset_of!(DevReentrantBifRegistration, module) as u64,
        offset_of!(DevReentrantBifRegistration, function) as u64,
        offset_of!(DevReentrantBifRegistration, arity) as u64,
        offset_of!(DevReentrantBifRegistration, base_cost) as u64,
        offset_of!(DevReentrantBifRegistration, schedule) as u64,
        offset_of!(DevReentrantBifRegistration, is_public) as u64,
        offset_of!(DevReentrantBifRegistration, start_mode) as u64,
        offset_of!(DevReentrantBifRegistration, _pad) as u64,
        offset_of!(DevReentrantBifRegistration, error_info_module) as u64,
        offset_of!(DevReentrantBifRegistration, native_impl) as u64,
        offset_of!(DevReentrantBifRegistration, origin) as u64,
        offset_of!(DevReentrantBifRegistration, start_fn) as u64,
        offset_of!(DevReentrantBifRegistration, resume_fn) as u64,
        offset_of!(DevReentrantBifRegistration, drop_fn) as u64,
        // CoreBifEnv (2), which a leaf's functions borrow from the host
        size_of::<CoreBifEnv<'static, 'static, 'static>>() as u64,
        align_of::<CoreBifEnv<'static, 'static, 'static>>() as u64,
    ]
}

/// Compile-time snapshot of [`DEV_ABI_SCHEMA_VERSION`], enum discriminants, and
/// `dreamvm_core_word` tag, header, and closure-flag constants for `AbiStamp` hashing.
#[must_use]
pub const fn dev_abi_constants_words() -> [u64; DEV_ABI_CONSTANTS_WORD_COUNT] {
    [
        // Schema version and enum sizes (5)
        DEV_ABI_SCHEMA_VERSION as u64,
        size_of::<DevStatus>() as u64,
        size_of::<DevStepKind>() as u64,
        size_of::<DevResumeKind>() as u64,
        size_of::<ReentrantBifSchedule>() as u64,
        // DevStatus discriminants (10)
        DevStatus::Ok as u64,
        DevStatus::BadArg as u64,
        DevStatus::SystemLimit as u64,
        DevStatus::OutOfMemory as u64,
        DevStatus::NotSupported as u64,
        DevStatus::Cancelled as u64,
        DevStatus::Panicked as u64,
        DevStatus::InvalidState as u64,
        DevStatus::AbiError as u64,
        DevStatus::NotRegistered as u64,
        // DevStepKind discriminants (11)
        DevStepKind::Pending as u64,
        DevStepKind::Yield as u64,
        DevStepKind::ApplyBeam as u64,
        DevStepKind::CallGen as u64,
        DevStepKind::Sleep as u64,
        DevStepKind::PdictGet as u64,
        DevStepKind::PdictPut as u64,
        DevStepKind::Done as u64,
        DevStepKind::Raised as u64,
        DevStepKind::Panicked as u64,
        DevStepKind::BifError as u64,
        // DevResumeKind discriminants (10)
        DevResumeKind::Poll as u64,
        DevResumeKind::ApplyReturned as u64,
        DevResumeKind::ApplyRaised as u64,
        DevResumeKind::CallReplied as u64,
        DevResumeKind::CallDown as u64,
        DevResumeKind::CallTimeout as u64,
        DevResumeKind::SleepFired as u64,
        DevResumeKind::PdictValue as u64,
        DevResumeKind::PdictAbsent as u64,
        DevResumeKind::Cancelled as u64,
        // ReentrantBifSchedule discriminants (3)
        ReentrantBifSchedule::Async as u64,
        ReentrantBifSchedule::Fiber as u64,
        ReentrantBifSchedule::Thread as u64,
        // DevStartMode size and discriminants (3)
        size_of::<DevStartMode>() as u64,
        DevStartMode::DetachedSlabs as u64,
        DevStartMode::ScopedTurn as u64,
        // BifErr discriminants (6)
        BifErr::BadArg as u64,
        BifErr::BadArity as u64,
        BifErr::BadMap as u64,
        BifErr::BadKey as u64,
        BifErr::SystemLimit as u64,
        BifErr::BadArith as u64,
        // Primary tags (9)
        TAG_MASK,
        TAG_SMALL,
        TAG_IMM,
        TAG_CONS,
        TAG_TUPLE,
        TAG_BOXED,
        TAG_HEADER,
        TAG_FORWARD,
        TAG_OVERFLOW,
        // SpaceId constants (5)
        SPACE_MASK as u64,
        SPACE_YOUNG as u64,
        SPACE_OLD as u64,
        SPACE_LITERAL as u64,
        SPACE_DETACHED as u64,
        // Immediate subtags (8)
        IMM_BYTE_MASK,
        IMM_NIL_TAG,
        IMM_EMPTY_TUPLE_TAG,
        IMM_NON_VALUE_TAG,
        IMM_CATCH_VAL_TAG,
        IMM_ATOM_TAG,
        IMM_PID_TAG,
        IMM_PORT_TAG,
        // Header subtags and HAMT header bits (18)
        HDR_SUBTAG_MASK,
        HDR_TUPLE,
        HDR_FLATMAP,
        HDR_HAMT_NODE,
        HAMT_COLLISION_BIT,
        HAMT_HEAD_BIT,
        HDR_BIG_INT,
        HDR_FLOAT,
        HDR_HEAP_BIN,
        HDR_SUB_BIN,
        HDR_REFC_BIN,
        HDR_MATCH_CTX,
        HDR_CLOSURE,
        HDR_COLD_HANDLE,
        HDR_NATIVE_REC,
        HDR_LOCAL_REF,
        HDR_EXTERNAL_ID,
        ERR_SENTINEL_TAG,
        // Closure and object header flags (8)
        CLOSURE_FLAG_EXT_FUN as u64,
        CLOSURE_FLAG_HAS_MOD_ID as u64,
        CLOSURE_FLAG_WIRE_FUN as u64,
        CLOSURE_FLAG_NATIVE_FUN as u64,
        BIG_INT_FLAG_NEGATIVE as u64,
        NATIVE_REC_FLAG_EXPORTED as u64,
        FLATMAP_FLAG_ALL_ATOMS as u64,
        FLATMAP_FLAG_SORTED_CANON as u64,
        // ColdKind and external identity header discriminants (8)
        size_of::<ColdKind>() as u64,
        ColdKind::Resource as u64,
        ColdKind::MagicRef as u64,
        ColdKind::NativeCallable as u64,
        EXT_ID_KIND_PID as u64,
        EXT_ID_KIND_PORT as u64,
        EXT_ID_KIND_REF as u64,
        EXT_REF_NODE_SLOT_MASK,
        // DevLiveViewCallback arities and ready tuple arity (5)
        DevLiveViewCallback::Mount.name_arity().1 as u64,
        DevLiveViewCallback::HandleEvent.name_arity().1 as u64,
        DevLiveViewCallback::HandleInfo.name_arity().1 as u64,
        DevLiveViewCallback::HandleParams.name_arity().1 as u64,
        8_u64, // :ready result tuple arity
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_discriminants_roundtrip_and_reject_unknown() {
        for v in 0..=9 {
            let status = DevStatus::from_u32(v).expect("valid DevStatus");
            assert_eq!(status as u32, v);
        }
        assert_eq!(DevStatus::from_u32(10), None);
        assert_eq!(DevStatus::from_u32(u32::MAX), None);

        for v in 0..=10 {
            let kind = DevStepKind::from_u32(v).expect("valid DevStepKind");
            assert_eq!(kind as u32, v);
        }
        assert_eq!(DevStepKind::from_u32(11), None);

        for v in 0..=9 {
            let kind = DevResumeKind::from_u32(v).expect("valid DevResumeKind");
            assert_eq!(kind as u32, v);
        }
        assert_eq!(DevResumeKind::from_u32(10), None);

        for v in 0..=1 {
            let mode = DevStartMode::from_u8(v).expect("valid DevStartMode");
            assert_eq!(mode as u8, v);
        }
        assert_eq!(DevStartMode::from_u8(2), None);
    }

    #[test]
    fn empty_descriptors_and_abi_word_tables_fit_single_blake3_chunk() {
        let empty_str = DevStaticStr::empty();
        assert!(empty_str.ptr.is_null());
        assert_eq!(empty_str.len, 0);

        let hello = DevStaticStr::from_static("hello");
        assert!(!hello.ptr.is_null());
        assert_eq!(hello.len, 5);

        let slab = DevOwnedSlab::empty();
        assert!(slab.opaque.is_null());
        assert!(slab.free_fn.is_none());
        assert!(slab.view.words_ptr.is_null());
        assert_eq!(slab.view.words_len, 0);

        let waker = DevWaker::empty();
        assert!(waker.data.is_null());
        assert!(waker.wake_fn.is_none());
        assert!(waker.clone_fn.is_none());
        assert!(waker.drop_fn.is_none());

        let layout = dev_abi_layout_words();
        let constants = dev_abi_constants_words();
        assert!(core::mem::size_of_val(&layout) <= 1024);
        assert!(core::mem::size_of_val(&constants) <= 1024);
        assert_eq!(constants[0], u64::from(DEV_ABI_SCHEMA_VERSION));
    }
}
