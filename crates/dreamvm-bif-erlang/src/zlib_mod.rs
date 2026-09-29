//! `zlib:*` BIF surface.
//!
//! OTP's `zlib` module is backed by a C NIF that links the canonical zlib C
//! library. DREAM's private NIFs use live `libz-sys` streams beneath the
//! preloaded `zlib.beam` wrappers. The backend choice
//! matters for byte identity: pure-Rust deflate backends diverge from OTP on
//! larger inputs. The real `dream_compression_pkg_diff` differential checks
//! compressed bytes from the public wrappers against pinned OTP.
//!
//! ## Scope
//!
//! ### One-shot operations (stateless):
//! - `zlib:compress/1` - zlib (deflate with header+checksum)
//! - `zlib:uncompress/1` - zlib decompress
//! - `zlib:zip/1` - raw deflate (no header)
//! - `zlib:unzip/1` - raw inflate (no header)
//! - `zlib:gzip/1` - gzip compress
//! - `zlib:gunzip/1` - gzip decompress
//!
//! ### Streaming operations (stateful through a resource):
//! - `zlib:open/0` - allocate stream, return `ZlibStreamResource`
//! - `zlib:close/1` - release stream
//! - `zlib:set_controlling_process/2` - transfer stream ownership (owner-enforced)
//! - `zlib:deflateInit/1,2,6` - initialize deflate stream
//! - `zlib:deflateSetDictionary/2` - set preset dictionary; returns adler32
//! - `zlib:deflate/2,3` - feed data, return compressed output
//! - `zlib:deflateEnd/1` - finalise deflate
//! - `zlib:inflateInit/1,2` - initialize inflate stream
//! - `zlib:inflate/2,3` - feed compressed data, return decompressed output
//! - `zlib:safeInflate/2` - incremental inflate; returns {continue,Out}|{finished,Out}
//! - `zlib:inflateEnd/1` - finalise inflate
//!
//! ## OTP compatibility notes
//!
//! The `crc32/1,2,3` and `adler32/2,3` functions on the `zlib` module were
//! removed in OTP 23 (replaced by `erlang:crc32` and `erlang:adler32`). They
//! are therefore not implemented here.
//!
//! ## Streaming design
//!
//! OTP's NIF streaming interface maintains a C zlib `z_stream` struct. DREAM's
//! selected resource holds audited live libz deflate/inflate owners behind a
//! mutex.
//!
//! Holding a live codec preserves stream state across calls, including
//! dictionary negotiation, reset, and the libz stream-end result used by
//! `safeInflate` to distinguish `{finished, Output}` from `{continue, Output}`.
//!
//! ## OTP sources
//!
//! - `erts/preloaded/src/zlib.erl`              -- Erlang wrapper, NIF declarations
//! - `erts/emulator/nifs/common/zlib_nif.c`     -- NIF implementation
//!   - `zlib_deflateSetDictionary`: calls `deflateSetDictionary`, returns `d->s.adler`
//!     (or recomputes from raw bytes for raw-deflate mode).
//!   - `zlib_codec` (`inflate_nif` path): returns `{continue, Output}` when
//!     bytes remain or output chunk is full; `{finished, Output}` when
//!     `Z_STREAM_END` and no trailing bytes; `{need_dictionary, Adler, Output}`
//!     on `Z_NEED_DICT`.

use std::any::Any;
#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use adler::{Adler32, adler32_slice};
use std::os::raw::c_int;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermProjectionRejection;

use crate::zlib_deflate_ffi::{DeflateFlush, RawDeflate};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::zlib_deflate_ffi::{DeflateInitError, DeflateStepStatus};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::zlib_inflate_ffi::{InflateInitError, InflateStatus, RawInflate};

use dreamvm_term::{ErasedResource, Pid, ResourceRef};

// ---------------------------------------------------------------------------
// Stream direction + mode
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ZlibMode {
    Zlib,
    Raw,
    Gzip,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum InflateMode {
    Zlib,
    Raw,
    Gzip,
    /// Select zlib or gzip framing from the first two input bytes.
    Auto,
}

/// Stateful deflate encoder.
///
/// Holds a live libz-sys `z_stream` (`RawDeflate`) so that `deflateSetDictionary/2`
/// can set a preset dictionary and `deflateParams/3` can change the level/strategy
/// mid-stream while keeping one inflatable stream, exactly as OTP's NIF does.
/// See `zlib_deflate_ffi` for why no safe wrapper exists.
pub(crate) struct DeflateStream {
    pub(crate) mode: ZlibMode,
    pub(crate) enc: RawDeflate,
}

/// End-of-stream behaviour for inflate streams.
///
/// Controls what happens when `inflate*` is called after the stream has
/// signalled `Z_STREAM_END` but there is still buffered input remaining.
///
/// OTP source: `erts/preloaded/src/zlib.erl` lines 134-136 (constants) and
/// `erts/emulator/nifs/common/zlib_nif.c` `zlib_eos_behavior_t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum EosBehavior {
    /// Raise `error:data_error` when post-EOS input is consumed.
    Error,
    /// Auto-reset the stream and continue decompressing post-EOS input.
    Reset,
    /// Silently drop any post-EOS buffered input (the default, matching
    /// `inflateInit/1` and `inflateInit/2`).
    Cut,
}

/// Stateful inflate decoder.
///
/// The selected path holds an exact-window libz stream across calls.
pub(crate) struct InflateStream {
    pub(crate) mode: InflateMode,
    /// Exact-window libz owner.
    selected_dec: Option<RawInflate>,
    /// True once `StreamEnd` has been returned by the underlying codec.
    pub(crate) eos: bool,
    /// End-of-stream behaviour set at `inflateInit` time.
    pub(crate) eos_behavior: EosBehavior,
}

#[derive(Debug)]
pub(crate) enum StreamState {
    Uninit,
    Deflate(Box<DeflateStream>),
    Inflate(Box<InflateStream>),
    Closed,
}

// These two are behind a Mutex. The deflate side owns a `RawDeflate` (a libz-sys
// `z_stream`, `Send` via the audited `unsafe impl` in `zlib_deflate_ffi`); the
// inflate side holds a `RawInflate` (Send through its audited owner). Debug is
// not available for the codec objects so we implement it manually.
impl std::fmt::Debug for DeflateStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeflateStream")
            .field("mode", &self.mode)
            .field("pending_len", &self.pending.len())
            .finish()
    }
}

impl std::fmt::Debug for InflateStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InflateStream")
            .field("mode", &self.mode)
            .field("pending_len", &self.pending.len())
            .field("eos", &self.eos)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// ZlibStreamResource
// ---------------------------------------------------------------------------

/// Opaque zlib stream resource.
///
/// Wraps the current stream direction + mode + live codec object behind a
/// `Mutex` for thread safety (required by `ErasedResource`). A `ResourceRef`
/// can cross physical scheduler and host threads, so the mutex serializes any
/// shared access. The controlling-process check keeps the ordinary BIF path
/// single-owner.
pub(crate) struct ZlibStreamResource {
    state: Mutex<StreamState>,
    /// Selected `enqueue_nif/2` owns complete source-free byte chunks until a
    /// codec NIF consumes them. The FIFO is independent of the stream
    /// stream buffer and shares this resource's controller/state lifetime.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_input: Mutex<VecDeque<SelectedZlibInputChunk>>,
    /// OTP's private progress stash owns one arbitrary term independent of
    /// the caller's heap. A selected setter detaches it before publication.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_stash: Mutex<Option<OwnedTerm>>,
    /// The controlling process, recorded at `open/0` and updated by
    /// `set_controlling_process/2`. `None` when the stream was opened off a
    /// scheduler slot (unit tests) where no caller pid is attributable; in that
    /// case ownership is not enforced (there is no identity to enforce against).
    /// This mirrors OTP's `zlib_data_t.controlling_process`
    /// (`zlib_nif.c::zlib_process_check`).
    owner: Mutex<Option<Pid>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibInputChunk {
    bytes: Vec<u8>,
    offset: usize,
}

impl ZlibStreamResource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(StreamState::Uninit),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_input: Mutex::new(VecDeque::new()),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_stash: Mutex::new(None),
            owner: Mutex::new(None),
        })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<ZlibStreamResource>())
    }
}

impl ErasedResource for ZlibStreamResource {
    fn is_closed(&self) -> bool {
        matches!(
            &*self.state.lock().unwrap_or_else(|p| p.into_inner()),
            StreamState::Closed
        )
    }

    fn force_close(&self) {
        if let Ok(mut g) = self.state.lock() {
            *g = StreamState::Closed;
            #[cfg(feature = "term-heap-kernel-migration")]
            self.selected_input
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            #[cfg(feature = "term-heap-kernel-migration")]
            self.selected_stash
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// The pid of the process currently executing this private NIF.
fn caller_pid() -> Option<Pid> {
    dreamvm_resources::async_bif::owning_pid_attribution()
}

// ---------------------------------------------------------------------------
// Streaming operations
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("one zlib NIF installs one exception terminal")
}

/// OTP's `open_nif/0` creates the resource for the preloaded `zlib:open/0`
/// wrapper. Retain the exact caller as its initial controller before exposing
/// the resource; every later stream operation checks that identity.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "open_nif",
    arity = 0,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_open_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let Some(owner) = caller_pid() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    let stream = ZlibStreamResource::new();
    *stream.owner.lock().unwrap_or_else(|p| p.into_inner()) = Some(owner);
    let resource = stream.into_resource_ref();
    match call.return_built(args, &[], move |builder| {
        let value = builder.resource(resource)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

/// OTP's `close_nif/1` closes only a resource owned by the current process.
/// Keep the state lock through result installation: a rejected destination
/// leaves the resource open, so replay can retry the same close.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "close_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_close_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |term| term.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_zlib_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_zlib_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_zlib_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(stream) = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
    else {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    };
    let Some(caller) = caller_pid() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    if stream
        .owner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        != Some(&caller)
    {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    if matches!(&*state, StreamState::Closed) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *state = StreamState::Closed;
    stream
        .selected_input
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    stream
        .selected_stash
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    outcome
}

/// OTP accepts only a VM-local PID as the new controller, including a PID
/// whose process has already exited. The argument checks precede the old
/// controller check; a closed resource can still transfer ownership. Hold the
/// controller lock through result installation so refusal leaves it unchanged.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "set_controller_nif",
    arity = 2,
    cost = 2,
    visibility = "private_nif"
)]
pub fn bif_zlib_set_controller_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let target = match args.with_term_ref(1, |term| term.with_pid(Clone::clone)) {
        Ok(Ok(Some(pid))) => pid,
        Ok(Ok(None)) => return selected_zlib_raise(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_zlib_raise(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_access_exception(rejection));
        }
    };
    let Some(vm) = crate::vm_registries::current_vm() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    // The trace-named predicate is precisely canonical identity-domain
    // membership, with no liveness test. That is OTP's enif_get_local_pid.
    if !vm.accepts_selected_trace_pid(&target) {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    }
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    let Some(caller) = caller_pid() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    let mut owner = stream.owner.lock().unwrap_or_else(|p| p.into_inner());
    if owner.as_ref() != Some(&caller) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *owner = Some(target);
    outcome
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_resource(args: BifArgs<'_>) -> Result<ResourceRef, ExceptionSpec> {
    let resource = match args.with_term_ref(0, |term| term.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    if resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .is_none()
    {
        return Err(ExceptionSpec::Badarg);
    }
    Ok(resource)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_check_controller(stream: &ZlibStreamResource) -> Result<(), ExceptionSpec> {
    let Some(caller) = caller_pid() else {
        return Err(ExceptionSpec::RustPanic);
    };
    if stream
        .owner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        != Some(&caller)
    {
        return Err(ExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_int(args: BifArgs<'_>, index: usize) -> Result<c_int, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_small()) {
        Ok(Some(value)) => c_int::try_from(value).map_err(|_| ExceptionSpec::Badarg),
        Ok(None) => Err(ExceptionSpec::Badarg),
        Err(rejection) => Err(crate::arith::selected_access_exception(rejection)),
    }
}

/// Store one arbitrary caller term in the resource-owned OTP progress stash.
/// Detachment is a complete root-inventory transaction. The detached owner
/// remains in the continuation until an `ok` terminal installs, so retry
/// cannot duplicate a store or lose the source.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "setStash_nif",
    arity = 2,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_zlib_set_stash_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if stream
        .selected_stash
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some()
    {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("error"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibSetStashSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibSetStashSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibSetStashSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [value] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibSetStash {
            resource: self.resource,
            value_root: Some(*value),
            value: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibSetStash {
    resource: ResourceRef,
    value_root: Option<YieldingRootId>,
    value: Option<OwnedTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibSetStash {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.value.is_none() {
                let root = self
                    .value_root
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let mut detached = context.take_owned_roots(&[root])?;
                let value = detached
                    .pop()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                self.value = Some(value);
                self.value_root = None;
            }
            let stream = self
                .resource
                .as_erased_any()
                .downcast_ref::<ZlibStreamResource>()
                .expect("the checked zlib resource retains its type");
            let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
            if matches!(&*state, StreamState::Closed) {
                context.raise_error(&[], |builder, _| {
                    let reason = builder.atom(erly_symbols::Atom::known("not_initialized"))?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 8 });
            }
            let mut stash = stream
                .selected_stash
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if stash.is_some() {
                context.raise_error(&[], |builder, _| {
                    let reason = builder.atom(erly_symbols::Atom::known("error"))?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 8 });
            }
            context.return_term(&[], |builder, _| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            })?;
            *stash = self.value.take();
            Ok(YieldingBifStep::Complete { reductions: 8 })
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Drop exactly one saved progress owner after the caller sees `ok`. OTP
/// raises `error:error` if no stash exists; the resource need not be in an
/// initialized codec state for this private operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "clearStash_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_clear_stash_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    // Close and force-close take state before stash. Retain that order through
    // this terminal so a successful clear and close cannot interleave.
    let _state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    let mut stash = stream
        .selected_stash
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if stash.is_none() {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("error"));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    stash.take();
    outcome
}

/// Read the resource-owned progress stash as `{ok, Value}` or `empty`.
/// The retained `OwnedTerm` remains in the resource until `clearStash_nif/1`;
/// a destination refusal can therefore clone the same exact immutable owner
/// and retry its one-root envelope without copying from a caller heap.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "getStash_nif",
    arity = 1,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_zlib_get_stash_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibGetStashSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibGetStashSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibGetStashSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibGetStash {
            resource: self.resource,
            snapshot: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibGetStash {
    resource: ResourceRef,
    /// Outer None means unsnapshotted; inner None is OTP's `empty` result.
    /// The snapshot survives a destination refusal and a later resource close.
    snapshot: Option<Option<OwnedTerm>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibGetStash {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.snapshot.is_none() {
                let stream = self
                    .resource
                    .as_erased_any()
                    .downcast_ref::<ZlibStreamResource>()
                    .expect("the checked zlib resource retains its type");
                // Clone the immutable owner under close's state -> stash lock
                // order, then release both before importing it. The term may
                // itself contain this resource, so import cannot run under
                // its state lock.
                let _state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
                let stash = stream
                    .selected_stash
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                self.snapshot = Some(stash.clone());
            }
            if let Some(value) = self.snapshot.as_ref().expect("stash was snapshotted") {
                context.return_owned_term_build(value.clone(), |builder, roots| {
                    let value =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    let result = builder.tuple(&[ok, value])?;
                    builder.select_result(result)
                })?;
            } else {
                context.return_term(&[], |builder, _| {
                    let empty = builder.atom(erly_symbols::Atom::known("empty"))?;
                    builder.select_result(empty)
                })?;
            }
            Ok(YieldingBifStep::Complete { reductions: 8 })
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Private OTP initializer. Its numeric options have already passed the
/// public wrapper's `arg_*/1` checks, but this NIF still validates C-int
/// admission and zlib's own parameter combinations before mutating the stream.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateInit_nif",
    arity = 6,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_init_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 5], ExceptionSpec> = (|| {
        Ok([
            selected_zlib_int(args, 1)?,
            selected_zlib_int(args, 2)?,
            selected_zlib_int(args, 3)?,
            selected_zlib_int(args, 4)?,
            selected_zlib_int(args, 5)?,
        ])
    })();
    let options = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let [level, method, window_bits, mem_level, strategy] = options;
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    if !matches!(&*state, StreamState::Uninit) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("already_initialized"));
    }
    if method != 8 {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
    }
    let mode = if window_bits < 0 {
        ZlibMode::Raw
    } else if (16..32).contains(&window_bits) {
        ZlibMode::Gzip
    } else {
        ZlibMode::Zlib
    };
    let encoder = match RawDeflate::new(level, window_bits, mem_level, strategy) {
        Ok(encoder) => encoder,
        Err(DeflateInitError::Stream) => {
            return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
        }
        Err(DeflateInitError::Memory) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("mem_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(DeflateInitError::Version) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("version_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(DeflateInitError::Other) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("unknown_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
    };
    let prepared = StreamState::Deflate(Box::new(DeflateStream { mode, enc: encoder }));
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *state = prepared;
    outcome
}

/// Private OTP initializer. `inflateInit/1,2,3` validates the public atoms
/// and forwards exact numeric window bits and end-of-stream behavior here.
/// Prepare the live libz stream before result installation, then commit it
/// only after `ok` is visible to the caller.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateInit_nif",
    arity = 3,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_init_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 2], ExceptionSpec> =
        (|| Ok([selected_zlib_int(args, 1)?, selected_zlib_int(args, 2)?]))();
    let [window_bits, eos_behavior] = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let eos_behavior = match eos_behavior {
        0 => EosBehavior::Error,
        1 => EosBehavior::Reset,
        2 => EosBehavior::Cut,
        _ => return selected_zlib_raise(call, ExceptionSpec::Badarg),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    if !matches!(&*state, StreamState::Uninit) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("already_initialized"));
    }
    let mode = if window_bits < 0 {
        InflateMode::Raw
    } else if window_bits >= 32 {
        InflateMode::Auto
    } else if window_bits >= 16 {
        InflateMode::Gzip
    } else {
        InflateMode::Zlib
    };
    let decoder = match RawInflate::new(window_bits) {
        Ok(decoder) => decoder,
        Err(InflateInitError::Stream) => {
            return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
        }
        Err(InflateInitError::Memory) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("mem_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(InflateInitError::Version) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("version_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(InflateInitError::Other) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("unknown_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
    };
    let prepared = StreamState::Inflate(Box::new(InflateStream {
        mode,
        selected_dec: Some(decoder),
        eos: false,
        eos_behavior,
    }));
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *state = prepared;
    outcome
}

/// Return the live inflate history window, as OTP's private NIF does.
/// A cached preset dictionary is insufficient after decoding moves the
/// window, so read the selected libz stream itself.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateGetDictionary_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_get_dictionary_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(32 * 1024).is_err() {
        return selected_zlib_raise(call, ExceptionSpec::SystemLimit);
    }
    bytes.resize(32 * 1024, 0);
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    let StreamState::Inflate(inflate) = &mut *state else {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    };
    let decoder = inflate
        .selected_dec
        .as_mut()
        .expect("selected inflate state holds its live libz decoder");
    let window: &mut [u8; 32 * 1024] = bytes
        .as_mut_slice()
        .try_into()
        .expect("reserved inflate dictionary has exact size");
    let length = match decoder.get_dictionary(window) {
        Ok(length) => length,
        Err(InflateStatus::StreamError) => {
            return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
        }
        Err(InflateStatus::DataError) => {
            return selected_zlib_raise(call, ExceptionSpec::ErrorName("data_error"));
        }
        Err(InflateStatus::MemoryError) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("mem_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(_) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("unknown_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
    };
    drop(state);
    bytes.truncate(length);
    call.return_binary(args, bytes).unwrap_or_else(|rejection| {
        selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibDictionaryKind {
    Deflate,
    Inflate,
}

/// The private dictionary NIFs inspect arbitrary iodata before calling
/// libz. Retain that lexical graph and copy it in bounded slices, then hold
/// the one libz result across destination refusal.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_dictionary_start<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: SelectedZlibDictionaryKind,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibDictionarySeed {
        resource,
        kind,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateSetDictionary_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_set_dictionary_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_dictionary_start(call, args, SelectedZlibDictionaryKind::Deflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateSetDictionary_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_set_dictionary_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_dictionary_start(call, args, SelectedZlibDictionaryKind::Inflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibDictionarySeed {
    resource: ResourceRef,
    kind: SelectedZlibDictionaryKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibDictionarySeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [dictionary] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibDictionary {
            resource: self.resource,
            kind: self.kind,
            stack: vec![*dictionary],
            binary_offset: 0,
            bytes: Vec::new(),
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedZlibDictionaryTerminal {
    Checksum(u32),
    Atom(&'static str),
    Error(&'static str),
    Badarg,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibDictionary {
    resource: ResourceRef,
    kind: SelectedZlibDictionaryKind,
    stack: Vec<YieldingRootId>,
    binary_offset: usize,
    bytes: Vec<u8>,
    terminal: Option<SelectedZlibDictionaryTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedZlibDictionary {
    const WORK_PER_SLICE: usize = 32 * 1024;

    fn collect(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<usize, YieldingResumeFailure> {
        let mut work = 0;
        while work < Self::WORK_PER_SLICE {
            let Some(&root) = self.stack.last() else {
                return Ok(work);
            };
            if let Some(len) = context.binary_len(root)? {
                if self.binary_offset == len {
                    context.release_root(root)?;
                    self.stack.pop();
                    self.binary_offset = 0;
                    work += 1;
                    continue;
                }
                let take = (len - self.binary_offset).min(Self::WORK_PER_SLICE - work);
                let Some(total) = self.bytes.len().checked_add(take) else {
                    self.terminal = Some(SelectedZlibDictionaryTerminal::SystemLimit);
                    return Ok(work);
                };
                if u32::try_from(total).is_err() {
                    self.terminal = Some(SelectedZlibDictionaryTerminal::SystemLimit);
                    return Ok(work);
                }
                self.bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = self.bytes.len();
                match context.with_binary_window(root, self.binary_offset, take, |window| {
                    self.bytes.extend_from_slice(window);
                }) {
                    Ok(Some(())) => self.binary_offset += take,
                    Ok(None) => {
                        self.bytes.truncate(before);
                        self.terminal = Some(SelectedZlibDictionaryTerminal::Badarg);
                        return Ok(work);
                    }
                    Err(error) => {
                        self.bytes.truncate(before);
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }
            if let Some(byte) = context.small_integer(root)? {
                if self.stack.len() == 1 || !(0..=255).contains(&byte) {
                    self.terminal = Some(SelectedZlibDictionaryTerminal::Badarg);
                    return Ok(work);
                }
                if u32::try_from(self.bytes.len().saturating_add(1)).is_err() {
                    self.terminal = Some(SelectedZlibDictionaryTerminal::SystemLimit);
                    return Ok(work);
                }
                self.bytes
                    .try_reserve(1)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                self.bytes.push(byte as u8);
                context.release_root(root)?;
                self.stack.pop();
                work += 1;
                continue;
            }
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(root)? {
                YieldingListCell::Nil => {
                    context.release_root(root)?;
                    self.stack.pop();
                }
                YieldingListCell::Cons { head } => self.stack.push(head),
                YieldingListCell::Improper => {
                    self.terminal = Some(SelectedZlibDictionaryTerminal::Badarg);
                    return Ok(work);
                }
            }
            work += 1;
        }
        Ok(work)
    }

    fn compute(&mut self) {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let Some(caller) = caller_pid() else {
            self.terminal = Some(SelectedZlibDictionaryTerminal::Error("badarg"));
            return;
        };
        if stream
            .owner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            != Some(&caller)
        {
            self.terminal = Some(SelectedZlibDictionaryTerminal::Error(
                "not_on_controlling_process",
            ));
            return;
        }
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        self.terminal = Some(match (&self.kind, &mut *state) {
            (SelectedZlibDictionaryKind::Deflate, StreamState::Deflate(deflate)) => {
                match deflate.enc.set_dictionary(&self.bytes) {
                    DeflateStepStatus::Ok => {
                        let checksum = if deflate.mode == ZlibMode::Raw {
                            let mut hash = Adler32::from_checksum(0);
                            hash.write_slice(&self.bytes);
                            hash.checksum()
                        } else {
                            adler32_slice(&self.bytes)
                        };
                        SelectedZlibDictionaryTerminal::Checksum(checksum)
                    }
                    DeflateStepStatus::MemoryError => {
                        SelectedZlibDictionaryTerminal::Atom("mem_error")
                    }
                    _ => SelectedZlibDictionaryTerminal::Error("stream_error"),
                }
            }
            (SelectedZlibDictionaryKind::Inflate, StreamState::Inflate(inflate)) => {
                let decoder = inflate
                    .selected_dec
                    .as_mut()
                    .expect("selected inflate holds its live decoder");
                match decoder.set_dictionary(&self.bytes) {
                    InflateStatus::Ok => SelectedZlibDictionaryTerminal::Atom("ok"),
                    InflateStatus::DataError => SelectedZlibDictionaryTerminal::Error("data_error"),
                    InflateStatus::MemoryError => SelectedZlibDictionaryTerminal::Atom("mem_error"),
                    _ => SelectedZlibDictionaryTerminal::Error("stream_error"),
                }
            }
            _ => SelectedZlibDictionaryTerminal::Error("not_initialized"),
        });
        self.bytes.clear();
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self
            .terminal
            .as_ref()
            .expect("dictionary terminal was computed")
        {
            SelectedZlibDictionaryTerminal::Checksum(checksum) => {
                let checksum = *checksum;
                context.return_term(&[], move |builder, _| {
                    let value = builder.small(i64::from(checksum))?;
                    builder.select_result(value)
                })?;
            }
            SelectedZlibDictionaryTerminal::Atom(name) => {
                let name = *name;
                context.return_term(&[], move |builder, _| {
                    let value = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(value)
                })?;
            }
            SelectedZlibDictionaryTerminal::Error(name) => {
                let name = *name;
                context.raise_error(&[], move |builder, _| {
                    let reason = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(reason)
                })?;
            }
            SelectedZlibDictionaryTerminal::Badarg => context.raise_badarg()?,
            SelectedZlibDictionaryTerminal::SystemLimit => context.raise_system_limit()?,
        }
        Ok(YieldingBifStep::Complete { reductions: 64 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibDictionary {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.terminal.is_none() {
                let work = self.collect(context)?;
                if self.terminal.is_none() && !self.stack.is_empty() {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: u32::try_from(work.div_ceil(32)).unwrap_or(1024).max(1),
                    });
                }
                if self.terminal.is_none() {
                    self.compute();
                }
            }
            self.publish(context)
        })();
        match result {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
            result => result,
        }
    }
}

/// Enqueue the binary vector produced by `erlang:iolist_to_iovec/1` in the
/// preloaded wrapper. The selected iovec producer yields while flattening
/// nested iodata, and this continuation copies its binary into a source-free
/// resource FIFO in bounded windows. A refused `ok` terminal leaves both the
/// FIFO and the completed bytes unchanged for retry.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "enqueue_nif",
    arity = 2,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_zlib_enqueue_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Deflate(_) | StreamState::Inflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibEnqueueSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEnqueueSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibEnqueueSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [iovec] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibEnqueue {
            resource: self.resource,
            iovec: *iovec,
            current: None,
            bytes: Vec::new(),
            complete: false,
            failure: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEnqueue {
    resource: ResourceRef,
    iovec: YieldingRootId,
    current: Option<SelectedZlibInputPart>,
    bytes: Vec<u8>,
    complete: bool,
    failure: Option<SelectedZlibEnqueueFailure>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibEnqueueFailure {
    Badarg,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibInputPart {
    Unmeasured(YieldingRootId),
    Measured {
        root: YieldingRootId,
        len: usize,
        offset: usize,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedZlibEnqueue {
    const WORK_PER_SLICE: usize = 32_000;

    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one zlib enqueue slice has bounded work")
    }

    fn raise_failure(
        context: &mut YieldingResumeContext<'_>,
        failure: SelectedZlibEnqueueFailure,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match failure {
            SelectedZlibEnqueueFailure::Badarg => context.raise_badarg()?,
            SelectedZlibEnqueueFailure::SystemLimit => context.raise_system_limit()?,
        }
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        if let Some(failure) = self.failure {
            return Self::raise_failure(context, failure, work);
        }
        while !self.complete && work < Self::WORK_PER_SLICE {
            if let Some(SelectedZlibInputPart::Unmeasured(root)) = self.current {
                let Some(len) = context.binary_len(root)? else {
                    self.failure = Some(SelectedZlibEnqueueFailure::Badarg);
                    return Self::raise_failure(context, SelectedZlibEnqueueFailure::Badarg, work);
                };
                let Some(total) = self.bytes.len().checked_add(len) else {
                    self.failure = Some(SelectedZlibEnqueueFailure::SystemLimit);
                    return Self::raise_failure(
                        context,
                        SelectedZlibEnqueueFailure::SystemLimit,
                        work,
                    );
                };
                let Some(bits) = total
                    .checked_mul(8)
                    .and_then(|bits| u64::try_from(bits).ok())
                else {
                    self.failure = Some(SelectedZlibEnqueueFailure::SystemLimit);
                    return Self::raise_failure(
                        context,
                        SelectedZlibEnqueueFailure::SystemLimit,
                        work,
                    );
                };
                if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                    self.failure = Some(SelectedZlibEnqueueFailure::SystemLimit);
                    return Self::raise_failure(
                        context,
                        SelectedZlibEnqueueFailure::SystemLimit,
                        work,
                    );
                }
                self.current = Some(SelectedZlibInputPart::Measured {
                    root,
                    len,
                    offset: 0,
                });
                work += 4;
                continue;
            }
            if let Some(SelectedZlibInputPart::Measured { root, len, offset }) = self.current {
                if offset == len {
                    context.release_root(root)?;
                    self.current = None;
                    work += 4;
                    continue;
                }
                let take = (len - offset).min(Self::WORK_PER_SLICE - work);
                self.bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = self.bytes.len();
                match context.with_binary_window(root, offset, take, |window| {
                    self.bytes.extend_from_slice(window);
                }) {
                    Ok(Some(())) => {
                        self.current = Some(SelectedZlibInputPart::Measured {
                            root,
                            len,
                            offset: offset + take,
                        })
                    }
                    Ok(None) => {
                        self.bytes.truncate(before);
                        self.failure = Some(SelectedZlibEnqueueFailure::Badarg);
                        return Self::raise_failure(
                            context,
                            SelectedZlibEnqueueFailure::Badarg,
                            work,
                        );
                    }
                    Err(error) => {
                        self.bytes.truncate(before);
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }
            match context.pop_list_root(self.iovec)? {
                YieldingListCell::Nil => {
                    context.release_root(self.iovec)?;
                    self.complete = true;
                }
                YieldingListCell::Improper => {
                    self.failure = Some(SelectedZlibEnqueueFailure::Badarg);
                    return Self::raise_failure(context, SelectedZlibEnqueueFailure::Badarg, work);
                }
                YieldingListCell::Cons { head } => {
                    self.current = Some(SelectedZlibInputPart::Unmeasured(head));
                }
            }
            work += 4;
        }
        if !self.complete {
            return Ok(YieldingBifStep::Yielded {
                reductions: Self::reductions(work),
            });
        }
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        if !matches!(&*state, StreamState::Deflate(_) | StreamState::Inflate(_)) {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !self.bytes.is_empty() {
            queue
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
        }
        context.return_term(&[], |builder, _| {
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(ok)
        })?;
        if !self.bytes.is_empty() {
            queue.push_back(SelectedZlibInputChunk {
                bytes: std::mem::take(&mut self.bytes),
                offset: 0,
            });
        }
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibEnqueue {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// One bounded invocation of OTP's private deflate codec. The public
/// `zlib:deflate/3` wrapper supplies 8 KiB input and output limits, and calls
/// this NIF repeatedly while it returns `continue`. The continuation retains
/// its completed result after the live zlib state advances, so destination
/// refusal can retry without replaying compression or queue consumption.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflate_nif",
    arity = 4,
    cost = 256,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    const CHUNK: c_int = 8 * 1024;
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 3], ExceptionSpec> = (|| {
        Ok([
            selected_zlib_int(args, 1)?,
            selected_zlib_int(args, 2)?,
            selected_zlib_int(args, 3)?,
        ])
    })();
    let [input_chunk, output_chunk, flush] = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    // The private NIF is not exported by pinned `zlib.erl`; these are its
    // literal wrapper limits. Keep the host operation bounded even if an
    // invalid private call reaches this surface.
    if input_chunk != CHUNK || output_chunk != CHUNK {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    }
    let flush = match flush {
        0 => DeflateFlush::None,
        2 => DeflateFlush::Sync,
        3 => DeflateFlush::Full,
        4 => DeflateFlush::Finish,
        _ => return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error")),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Deflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedDeflateSeed {
        resource,
        flush,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeflateSeed {
    resource: ResourceRef,
    flush: DeflateFlush,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedDeflateSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedDeflate {
            resource: self.resource,
            flush: self.flush,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDeflateTerminal {
    Chunk { finished: bool, bytes: Vec<u8> },
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeflate {
    resource: ResourceRef,
    flush: DeflateFlush,
    terminal: Option<SelectedDeflateTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDeflate {
    const CHUNK: usize = 8 * 1024;

    fn compute(&mut self) -> Result<(), YieldingResumeFailure> {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let StreamState::Deflate(deflate) = &mut *state else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut output = Vec::new();
        output
            .try_reserve_exact(Self::CHUNK)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        output.resize(Self::CHUNK, 0);
        let mut consumed = 0usize;
        let mut produced = 0usize;
        let mut status = DeflateStepStatus::Ok;

        while status == DeflateStepStatus::Ok
            && !queue.is_empty()
            && consumed < Self::CHUNK
            && produced < Self::CHUNK
        {
            let front = queue.front().expect("nonempty queue has a front");
            let available = &front.bytes[front.offset..];
            let take = available.len().min(Self::CHUNK - consumed);
            let step = deflate
                .enc
                .step(
                    &available[..take],
                    &mut output[produced..],
                    DeflateFlush::None,
                )
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            consumed += step.consumed;
            produced += step.produced;
            status = step.status;
            let front = queue.front_mut().expect("stepped front remains queued");
            front.offset += step.consumed;
            if front.offset == front.bytes.len() {
                queue.pop_front();
            }
            if step.consumed == 0 && step.produced == 0 {
                break;
            }
        }

        if status == DeflateStepStatus::Ok && queue.is_empty() && produced < Self::CHUNK {
            let step = deflate
                .enc
                .step(&[], &mut output[produced..], self.flush)
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            produced += step.produced;
            status = step.status;
        }
        let queue_remaining = !queue.is_empty();
        output.truncate(produced);
        self.terminal = Some(match status {
            DeflateStepStatus::StreamError => SelectedDeflateTerminal::Error("stream_error"),
            DeflateStepStatus::DataError => SelectedDeflateTerminal::Error("data_error"),
            DeflateStepStatus::MemoryError => SelectedDeflateTerminal::Atom("mem_error"),
            DeflateStepStatus::VersionError => SelectedDeflateTerminal::Atom("version_error"),
            DeflateStepStatus::Errno | DeflateStepStatus::Other => {
                SelectedDeflateTerminal::Atom("unknown_error")
            }
            DeflateStepStatus::Ok | DeflateStepStatus::StreamEnd | DeflateStepStatus::Buffer
                if consumed == 0 && produced == 0 && queue_remaining =>
            {
                SelectedDeflateTerminal::Error("data_error")
            }
            DeflateStepStatus::Ok | DeflateStepStatus::StreamEnd | DeflateStepStatus::Buffer => {
                SelectedDeflateTerminal::Chunk {
                    finished: !queue_remaining && produced < Self::CHUNK,
                    bytes: output,
                }
            }
        });
        Ok(())
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let terminal = self.terminal.as_ref().expect("codec result is retained");
        match terminal {
            SelectedDeflateTerminal::Chunk { finished, bytes } => {
                let finished = *finished;
                let mut copy = Vec::new();
                copy.try_reserve_exact(bytes.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                copy.extend_from_slice(bytes);
                context.return_term(&[], move |builder, _| {
                    let tag = builder.atom(erly_symbols::Atom::known(if finished {
                        "finished"
                    } else {
                        "continue"
                    }))?;
                    let nil = builder.nil()?;
                    let chunks = if copy.is_empty() {
                        nil
                    } else {
                        let binary =
                            builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                        builder.cons(binary, nil)?
                    };
                    let result = builder.tuple(&[tag, chunks])?;
                    builder.select_result(result)
                })?;
            }
            SelectedDeflateTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedDeflateTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 256 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedDeflate {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.terminal.is_none() {
                self.compute()?;
            }
            self.publish(context)
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// OTP's private inflate codec uses an 8 KiB input window and a 16 KiB output
/// window. Keep the source-free queue and decoder under the resource lock,
/// then retain the complete reply after any irreversible zlib step. A refused
/// destination install retries the reply without consuming input twice.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflate_nif",
    arity = 4,
    cost = 768,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 3], ExceptionSpec> = (|| {
        Ok([
            selected_zlib_int(args, 1)?,
            selected_zlib_int(args, 2)?,
            selected_zlib_int(args, 3)?,
        ])
    })();
    let [input_chunk, output_chunk, flush] = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    // Pinned `zlib.erl` keeps these private NIF limits literal and never
    // exports the NIF. Reject a mismatched private call before host work.
    if input_chunk != 8 * 1024 || output_chunk != 16 * 1024 {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    }
    if flush != 0 {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
    }
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Inflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedInflateSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedInflateSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedInflateSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedInflate {
            resource: self.resource,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedInflateTerminal {
    Chunk { finished: bool, bytes: Vec<u8> },
    NeedDictionary { adler: u32, bytes: Vec<u8> },
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedInflate {
    resource: ResourceRef,
    terminal: Option<SelectedInflateTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedInflate {
    const INPUT_CHUNK: usize = 8 * 1024;
    const OUTPUT_CHUNK: usize = 16 * 1024;

    fn compute(&mut self) -> Result<(), YieldingResumeFailure> {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let StreamState::Inflate(inflate) = &mut *state else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if inflate.eos && !queue.is_empty() && inflate.eos_behavior == EosBehavior::Error {
            self.terminal = Some(SelectedInflateTerminal::Error("data_error"));
            return Ok(());
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(Self::OUTPUT_CHUNK)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        output.resize(Self::OUTPUT_CHUNK, 0);
        let decoder = inflate
            .selected_dec
            .as_mut()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if inflate.eos && !queue.is_empty() {
            match inflate.eos_behavior {
                EosBehavior::Error => unreachable!("handled before allocation"),
                EosBehavior::Reset => {
                    let status = decoder.reset();
                    if status != InflateStatus::Ok {
                        self.terminal = Some(Self::status_terminal(status));
                        return Ok(());
                    }
                    inflate.eos = false;
                }
                EosBehavior::Cut => queue.clear(),
            }
        }

        let mut consumed = 0usize;
        let mut produced = 0usize;
        let mut status = InflateStatus::Ok;
        let mut adler = 0u32;
        while status == InflateStatus::Ok
            && !queue.is_empty()
            && consumed < Self::INPUT_CHUNK
            && produced < Self::OUTPUT_CHUNK
        {
            let front = queue.front().expect("nonempty queue has a front");
            let available = &front.bytes[front.offset..];
            let take = available.len().min(Self::INPUT_CHUNK - consumed);
            let step = decoder
                .step(&available[..take], &mut output[produced..])
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            consumed += step.consumed;
            produced += step.produced;
            status = step.status;
            adler = step.adler;
            let front = queue.front_mut().expect("stepped front remains queued");
            front.offset += step.consumed;
            if front.offset == front.bytes.len() {
                queue.pop_front();
            }
            if step.consumed == 0 && step.produced == 0 {
                break;
            }
        }
        if status == InflateStatus::Ok && queue.is_empty() && produced < Self::OUTPUT_CHUNK {
            let step = decoder
                .step(&[], &mut output[produced..])
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            produced += step.produced;
            status = step.status;
            adler = step.adler;
        }
        if status == InflateStatus::StreamEnd {
            inflate.eos = true;
        }
        let queue_remaining = !queue.is_empty();
        output.truncate(produced);
        self.terminal = Some(match status {
            InflateStatus::StreamError => SelectedInflateTerminal::Error("stream_error"),
            InflateStatus::DataError => SelectedInflateTerminal::Error("data_error"),
            InflateStatus::MemoryError => SelectedInflateTerminal::Atom("mem_error"),
            InflateStatus::VersionError => SelectedInflateTerminal::Atom("version_error"),
            InflateStatus::Errno | InflateStatus::Other => {
                SelectedInflateTerminal::Atom("unknown_error")
            }
            InflateStatus::Ok
            | InflateStatus::StreamEnd
            | InflateStatus::Buffer
            | InflateStatus::NeedDictionary
                if consumed == 0 && produced == 0 && queue_remaining =>
            {
                SelectedInflateTerminal::Error("data_error")
            }
            InflateStatus::NeedDictionary => SelectedInflateTerminal::NeedDictionary {
                adler,
                bytes: output,
            },
            InflateStatus::Ok | InflateStatus::StreamEnd | InflateStatus::Buffer => {
                SelectedInflateTerminal::Chunk {
                    finished: !queue_remaining && produced < Self::OUTPUT_CHUNK,
                    bytes: output,
                }
            }
        });
        Ok(())
    }

    fn status_terminal(status: InflateStatus) -> SelectedInflateTerminal {
        match status {
            InflateStatus::StreamError => SelectedInflateTerminal::Error("stream_error"),
            InflateStatus::DataError => SelectedInflateTerminal::Error("data_error"),
            InflateStatus::MemoryError => SelectedInflateTerminal::Atom("mem_error"),
            InflateStatus::VersionError => SelectedInflateTerminal::Atom("version_error"),
            _ => SelectedInflateTerminal::Atom("unknown_error"),
        }
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let terminal = self.terminal.as_ref().expect("codec result is retained");
        match terminal {
            SelectedInflateTerminal::Chunk { bytes, .. }
            | SelectedInflateTerminal::NeedDictionary { bytes, .. } => {
                let mut copy = Vec::new();
                copy.try_reserve_exact(bytes.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                copy.extend_from_slice(bytes);
                let (tag, adler) = match terminal {
                    SelectedInflateTerminal::Chunk { finished, .. } => {
                        (if *finished { "finished" } else { "continue" }, None)
                    }
                    SelectedInflateTerminal::NeedDictionary { adler, .. } => {
                        ("need_dictionary", Some(*adler))
                    }
                    _ => unreachable!("matched a chunk terminal"),
                };
                context.return_term(&[], move |builder, _| {
                    let tag = builder.atom(erly_symbols::Atom::known(tag))?;
                    let nil = builder.nil()?;
                    let chunks = if copy.is_empty() {
                        nil
                    } else {
                        let binary =
                            builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                        builder.cons(binary, nil)?
                    };
                    let result = if let Some(adler) = adler {
                        let adler = builder.small(i64::from(adler))?;
                        builder.tuple(&[tag, adler, chunks])?
                    } else {
                        builder.tuple(&[tag, chunks])?
                    };
                    builder.select_result(result)
                })?;
            }
            SelectedInflateTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedInflateTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 768 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedInflate {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.terminal.is_none() {
                self.compute()?;
            }
            self.publish(context)
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Both one-shot directions in pinned `zlib.erl` end their live stream before
/// `close/1`. The host end call frees zlib state even when it reports an error,
/// so retain its result in a continuation until the return or exception
/// terminal installs. A refused terminal never ends the stream a second time.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibEndKind {
    Deflate,
    Inflate,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_end_nif<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: SelectedZlibEndKind,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let active = {
        let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        matches!(
            (kind, &*state),
            (SelectedZlibEndKind::Deflate, StreamState::Deflate(_))
                | (SelectedZlibEndKind::Inflate, StreamState::Inflate(_))
        )
    };
    if !active {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibEndSeed {
        resource,
        kind,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateEnd_nif",
    arity = 1,
    cost = 16,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_end_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_end_nif(call, args, SelectedZlibEndKind::Deflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateEnd_nif",
    arity = 1,
    cost = 16,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_end_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_end_nif(call, args, SelectedZlibEndKind::Inflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEndSeed {
    resource: ResourceRef,
    kind: SelectedZlibEndKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibEndSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibEnd {
            resource: self.resource,
            kind: self.kind,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibEndTerminal {
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEnd {
    resource: ResourceRef,
    kind: SelectedZlibEndKind,
    terminal: Option<SelectedZlibEndTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedZlibEnd {
    fn compute(&mut self) {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut stash = stream
            .selected_stash
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let active = matches!(
            (self.kind, &*state),
            (SelectedZlibEndKind::Deflate, StreamState::Deflate(_))
                | (SelectedZlibEndKind::Inflate, StreamState::Inflate(_))
        );
        if !active {
            self.terminal = Some(SelectedZlibEndTerminal::Error("not_initialized"));
            return;
        }
        let queued = !queue.is_empty();
        let old = std::mem::replace(&mut *state, StreamState::Uninit);
        let terminal = match (self.kind, old) {
            (SelectedZlibEndKind::Deflate, StreamState::Deflate(deflate)) => {
                let DeflateStream { enc, .. } = *deflate;
                match enc.end() {
                    DeflateStepStatus::Ok if queued => SelectedZlibEndTerminal::Error("data_error"),
                    DeflateStepStatus::Ok => SelectedZlibEndTerminal::Atom("ok"),
                    DeflateStepStatus::StreamEnd => SelectedZlibEndTerminal::Atom("stream_end"),
                    DeflateStepStatus::Buffer => SelectedZlibEndTerminal::Atom("buf_error"),
                    DeflateStepStatus::DataError => SelectedZlibEndTerminal::Error("data_error"),
                    DeflateStepStatus::StreamError => {
                        SelectedZlibEndTerminal::Error("stream_error")
                    }
                    DeflateStepStatus::MemoryError => SelectedZlibEndTerminal::Atom("mem_error"),
                    DeflateStepStatus::VersionError => {
                        SelectedZlibEndTerminal::Atom("version_error")
                    }
                    _ => SelectedZlibEndTerminal::Atom("unknown_error"),
                }
            }
            (SelectedZlibEndKind::Inflate, StreamState::Inflate(mut inflate)) => {
                let eos = inflate.eos;
                let decoder = inflate
                    .selected_dec
                    .take()
                    .expect("selected inflate state retains its live decoder");
                match decoder.end() {
                    InflateStatus::Ok if !eos || queued => {
                        SelectedZlibEndTerminal::Error("data_error")
                    }
                    InflateStatus::Ok => SelectedZlibEndTerminal::Atom("ok"),
                    InflateStatus::StreamEnd => SelectedZlibEndTerminal::Atom("stream_end"),
                    InflateStatus::Buffer => SelectedZlibEndTerminal::Atom("buf_error"),
                    InflateStatus::DataError => SelectedZlibEndTerminal::Error("data_error"),
                    InflateStatus::StreamError => SelectedZlibEndTerminal::Error("stream_error"),
                    InflateStatus::MemoryError => SelectedZlibEndTerminal::Atom("mem_error"),
                    InflateStatus::VersionError => SelectedZlibEndTerminal::Atom("version_error"),
                    _ => SelectedZlibEndTerminal::Atom("unknown_error"),
                }
            }
            _ => SelectedZlibEndTerminal::Error("not_initialized"),
        };
        queue.clear();
        stash.take();
        self.terminal = Some(terminal);
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self
            .terminal
            .expect("end status is retained until publication")
        {
            SelectedZlibEndTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedZlibEndTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 16 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibEnd {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.terminal.is_none() {
            self.compute();
        }
        match self.publish(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Both reset NIFs drop queued input and progress stash even when libz reports
/// an error. Retain the status across a refused terminal so a retry never
/// resets the same live stream twice.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibResetKind {
    Deflate,
    Inflate,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_reset_nif<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: SelectedZlibResetKind,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let active = {
        let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        matches!(
            (kind, &*state),
            (SelectedZlibResetKind::Deflate, StreamState::Deflate(_))
                | (SelectedZlibResetKind::Inflate, StreamState::Inflate(_))
        )
    };
    if !active {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibResetSeed {
        resource,
        kind,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateReset_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_reset_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_reset_nif(call, args, SelectedZlibResetKind::Deflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateReset_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_reset_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_reset_nif(call, args, SelectedZlibResetKind::Inflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibResetSeed {
    resource: ResourceRef,
    kind: SelectedZlibResetKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibResetSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibReset {
            resource: self.resource,
            kind: self.kind,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibResetTerminal {
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibReset {
    resource: ResourceRef,
    kind: SelectedZlibResetKind,
    terminal: Option<SelectedZlibResetTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedZlibReset {
    fn compute(&mut self) {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let terminal = match (self.kind, &mut *state) {
            (SelectedZlibResetKind::Deflate, StreamState::Deflate(deflate)) => {
                let status = deflate.enc.reset();
                match status {
                    Ok(()) => SelectedZlibResetTerminal::Atom("ok"),
                    // Pinned zlib deflate.c::deflateReset returns only Z_OK or
                    // Z_STREAM_ERROR for a live stream.
                    Err(()) => SelectedZlibResetTerminal::Error("stream_error"),
                }
            }
            (SelectedZlibResetKind::Inflate, StreamState::Inflate(inflate)) => {
                let status = inflate
                    .selected_dec
                    .as_mut()
                    .expect("selected inflate state retains its live decoder")
                    .reset();
                inflate.eos = false;
                match status {
                    InflateStatus::Ok => SelectedZlibResetTerminal::Atom("ok"),
                    InflateStatus::StreamEnd => SelectedZlibResetTerminal::Atom("stream_end"),
                    InflateStatus::Buffer => SelectedZlibResetTerminal::Atom("buf_error"),
                    InflateStatus::DataError => SelectedZlibResetTerminal::Error("data_error"),
                    InflateStatus::StreamError => SelectedZlibResetTerminal::Error("stream_error"),
                    InflateStatus::MemoryError => SelectedZlibResetTerminal::Atom("mem_error"),
                    InflateStatus::VersionError => SelectedZlibResetTerminal::Atom("version_error"),
                    InflateStatus::NeedDictionary | InflateStatus::Errno | InflateStatus::Other => {
                        SelectedZlibResetTerminal::Atom("unknown_error")
                    }
                }
            }
            _ => {
                self.terminal = Some(SelectedZlibResetTerminal::Error("not_initialized"));
                return;
            }
        };
        // zlib_nif.c::zlib_reset_input also frees stash_env. Keep the same
        // state -> input -> stash lock order as close and force_close.
        stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        stream
            .selected_stash
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        self.terminal = Some(terminal);
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self
            .terminal
            .expect("reset status retained until publication")
        {
            SelectedZlibResetTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedZlibResetTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 5 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibReset {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.terminal.is_none() {
            self.compute();
        }
        match self.publish(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// The BEAM wrapper sync-flushes the resource before this private NIF, then
/// saves that output in the resource stash after an ok result. The NIF itself
/// changes only libz parameters and returns a status. Retain that status
/// across destination refusal so replay cannot apply the change twice.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateParams_nif",
    arity = 3,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_params_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let level = match selected_zlib_int(args, 1) {
        Ok(level) => level,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let strategy = match selected_zlib_int(args, 2) {
        Ok(strategy) => strategy,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Deflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedDeflateParamsSeed {
        resource,
        level,
        strategy,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeflateParamsSeed {
    resource: ResourceRef,
    level: c_int,
    strategy: c_int,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedDeflateParamsSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedDeflateParams {
            resource: self.resource,
            level: self.level,
            strategy: self.strategy,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedDeflateParamsTerminal {
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeflateParams {
    resource: ResourceRef,
    level: c_int,
    strategy: c_int,
    terminal: Option<SelectedDeflateParamsTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDeflateParams {
    fn compute(&mut self) {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let StreamState::Deflate(deflate) = &mut *state else {
            self.terminal = Some(SelectedDeflateParamsTerminal::Error("not_initialized"));
            return;
        };
        self.terminal = Some(match deflate.enc.params(self.level, self.strategy) {
            DeflateStepStatus::Ok => SelectedDeflateParamsTerminal::Atom("ok"),
            DeflateStepStatus::Buffer => SelectedDeflateParamsTerminal::Atom("buf_error"),
            DeflateStepStatus::StreamError => SelectedDeflateParamsTerminal::Error("stream_error"),
            // Pinned zlib deflate.c::deflateParams returns only Z_OK,
            // Z_STREAM_ERROR, or Z_BUF_ERROR. Keep the generic zlib_return
            // projection for other status codes should the linked libz vary.
            DeflateStepStatus::StreamEnd => SelectedDeflateParamsTerminal::Atom("stream_end"),
            DeflateStepStatus::DataError => SelectedDeflateParamsTerminal::Error("data_error"),
            DeflateStepStatus::MemoryError => SelectedDeflateParamsTerminal::Atom("mem_error"),
            DeflateStepStatus::VersionError => SelectedDeflateParamsTerminal::Atom("version_error"),
            DeflateStepStatus::Errno | DeflateStepStatus::Other => {
                SelectedDeflateParamsTerminal::Atom("unknown_error")
            }
        });
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self
            .terminal
            .expect("params status retained until publication")
        {
            SelectedDeflateParamsTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedDeflateParamsTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 5 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedDeflateParams {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.terminal.is_none() {
            self.compute();
        }
        match self.publish(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}
