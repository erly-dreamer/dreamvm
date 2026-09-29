//! `prim_buffer` NIF surface.
//!
//! OTP's `prim_buffer` module is a mutable byte buffer backed by a C NIF. It
//! exists to break out buffering logic from NIF and driver code, and is the
//! substrate under `file:read_line/1` and other buffered I/O paths.
//!
//! The selected resource keeps OTP's iovec segments and small-write
//! accumulator under one mutex. This preserves the head binary's backing
//! extent when `read_iovec/2` takes a subbinary from it.
//!
//! ## NIFs implemented
//!
//! | NIF                            | OTP NIF name       |
//! |--------------------------------|--------------------|
//! | `prim_buffer:new/0`            | `new_nif`          |
//! | `prim_buffer:size/1`           | `size_nif`         |
//! | `prim_buffer:peek_head/1`      | `peek_head_nif`    |
//! | `prim_buffer:copying_read/2`   | `copying_read_nif` |
//! | `prim_buffer:write/2`          | `write_nif`        |
//! | `prim_buffer:skip/2`           | `skip_nif`         |
//! | `prim_buffer:find_byte_index/2`| `find_nif`         |
//! | `prim_buffer:try_lock/1`       | `trylock_nif`      |
//! | `prim_buffer:unlock/1`         | `unlock_nif`       |
//!
//! OTP's `wipe/1` is a BEAM function that calls `skip(Buf, size(Buf))`.

use std::any::Any;
#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, Term};

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("one prim_buffer BIF installs at most one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_install_error(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_access_error(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

// ---------------------------------------------------------------------------
// Error helpers
// ---------------------------------------------------------------------------

fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

fn atom_ok() -> Term {
    static OK: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok atom"))
        .clone();
    Term::atom(a)
}

fn atom_not_found() -> Term {
    static NOT_FOUND: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = NOT_FOUND
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"not_found").expect("not_found atom"))
        .clone();
    Term::atom(a)
}

fn atom_acquired() -> Term {
    static ACQUIRED: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = ACQUIRED
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"acquired").expect("acquired atom"))
        .clone();
    Term::atom(a)
}

fn atom_busy() -> Term {
    static BUSY: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = BUSY
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"busy").expect("busy atom"))
        .clone();
    Term::atom(a)
}

fn exception_lock_order_violation() -> Exception {
    // OTP: unlock_nif raises lock_order_violation when CAS(1->0) fails
    // (buffer was not locked). We map this to an error exception carrying
    // the atom `lock_order_violation`, matching OTP's `enif_raise_exception`.
    static ATOM: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"lock_order_violation")
                .expect("lock_order_violation atom")
        })
        .clone();
    Exception::error(Term::atom(a))
}

// ---------------------------------------------------------------------------
// PrimBufferResource -- the backing growable byte buffer
// ---------------------------------------------------------------------------

/// A growable byte buffer, stored as a `Repr::Resource` term.
///
/// The Mutex protects the byte queue across scheduler threads.
///
/// `external_lock` mirrors OTP's `buffer_data_t.external_lock` atomic:
/// an advisory mutex used by callers of `try_lock/1` and `unlock/1`,
/// separate from the Mutex guarding the buffer bytes. `false` = unlocked,
/// `true` = locked (OTP: `0` / `1`).
struct PrimBufferResource {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    buf: Mutex<Vec<u8>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    selected: Mutex<SelectedBufferState>,
    /// Advisory lock mirroring OTP's `external_lock` atomic.
    /// `false` = unlocked, `true` = locked.
    external_lock: AtomicBool,
}

impl PrimBufferResource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            buf: Mutex::new(Vec::new()),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected: Mutex::new(SelectedBufferState::default()),
            external_lock: AtomicBool::new(false),
        })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<PrimBufferResource>())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedBufferSegment {
    backing: Arc<[u8]>,
    offset: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct SelectedBufferState {
    queue: VecDeque<SelectedBufferSegment>,
    accumulator: Vec<u8>,
    len: usize,
    generation: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PreparedBufferAppend {
    next_len: usize,
    next_generation: u64,
    flush_backing: Option<Arc<[u8]>>,
    direct: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedBufferState {
    fn prepare_flush(&mut self) -> Result<Option<Arc<[u8]>>, YieldingResumeFailure> {
        if self.accumulator.is_empty() {
            return Ok(None);
        }
        self.queue
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        Ok(Some(Arc::from(self.accumulator.as_slice())))
    }

    fn commit_flush(&mut self, backing: Option<Arc<[u8]>>) {
        if let Some(backing) = backing {
            self.queue
                .push_back(SelectedBufferSegment { backing, offset: 0 });
            self.accumulator.clear();
        }
    }

    fn segment(&self, index: usize) -> Option<&[u8]> {
        if let Some(segment) = self.queue.get(index) {
            Some(&segment.backing[segment.offset..])
        } else if index == self.queue.len() && !self.accumulator.is_empty() {
            Some(&self.accumulator)
        } else {
            None
        }
    }

    /// Called after terminal admission. It changes only offsets and queue
    /// nodes, so it cannot refuse a committed return.
    fn discard_prefix(&mut self, mut count: usize) {
        debug_assert!(count <= self.len);
        self.len -= count;
        while count != 0 {
            if let Some(front) = self.queue.front_mut() {
                let available = front.backing.len() - front.offset;
                if count < available {
                    front.offset += count;
                    break;
                }
                count -= available;
                self.queue.pop_front();
            } else {
                self.accumulator.drain(..count);
                break;
            }
        }
    }

    fn prepare_append(
        &mut self,
        chunk: &[Arc<[u8]>],
        chunk_len: usize,
    ) -> Result<Option<PreparedBufferAppend>, YieldingResumeFailure> {
        if chunk_len == 0 {
            return Ok(None);
        }
        let next_len = self
            .len
            .checked_add(chunk_len)
            .ok_or(YieldingResumeFailure::Build)?;
        let next_generation = self
            .generation
            .checked_add(1)
            .ok_or(YieldingResumeFailure::Build)?;
        let flush = self.accumulator.len() + chunk_len >= 2048;
        let direct = flush && chunk_len >= 1024;
        let queue_growth = usize::from(flush && !self.accumulator.is_empty())
            + if direct {
                chunk.iter().filter(|item| !item.is_empty()).count()
            } else {
                0
            };
        self.queue
            .try_reserve(queue_growth)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        if !direct {
            self.accumulator
                .try_reserve(chunk_len)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
        }
        let flush_backing = if flush { self.prepare_flush()? } else { None };
        Ok(Some(PreparedBufferAppend {
            next_len,
            next_generation,
            flush_backing,
            direct,
        }))
    }

    fn commit_append(&mut self, chunk: &[Arc<[u8]>], prepared: PreparedBufferAppend) {
        self.commit_flush(prepared.flush_backing);
        if prepared.direct {
            for item in chunk.iter().filter(|item| !item.is_empty()) {
                self.queue.push_back(SelectedBufferSegment {
                    backing: Arc::clone(item),
                    offset: 0,
                });
            }
        } else {
            for item in chunk {
                self.accumulator.extend_from_slice(item);
            }
        }
        self.len = prepared.next_len;
        self.generation = prepared.next_generation;
    }
}

impl ErasedResource for PrimBufferResource {
    fn is_closed(&self) -> bool {
        // Buffers hold no scarce resource to track; they are alive until GC.
        false
    }

    fn force_close(&self) {
        // No-op: plain memory, GC reclaims it.
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Typed downcast helper
// ---------------------------------------------------------------------------

/// Downcast a term to a `&PrimBufferResource`, returning `badarg` on any
/// mismatch.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn as_prim_buffer(term: &Term) -> Result<&PrimBufferResource, Exception> {
    let ReprView::Resource(r) = term.view() else {
        return Err(badarg());
    };
    if r.type_name() != std::any::type_name::<PrimBufferResource>() {
        return Err(badarg());
    }
    r.as_erased_any()
        .downcast_ref::<PrimBufferResource>()
        .ok_or_else(badarg)
}

/// Borrow the locked `Vec<u8>` from a `prim_buffer` resource term.
///
/// Validates the `Repr::Resource` type name and downcasts; returns
/// `badarg` on any mismatch.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn with_buf<F, R>(term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&mut Vec<u8>) -> Result<R, Exception>,
{
    let res = as_prim_buffer(term)?;
    let mut guard = res.buf.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut guard)
}

// ---------------------------------------------------------------------------
// iodata flattening (local copy; same pattern as checksum.rs / zlib_mod.rs)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn flatten_iodata(term: &Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    append_iodata(term, &mut out)?;
    Ok(out)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iodata(term: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match term.view() {
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(term, out),
        _ => Err(badarg()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                append_iolist_elem(head, out)?;
                cursor = tail;
            }
            ReprView::Binary(v) => {
                out.extend_from_slice(v);
                return Ok(());
            }
            _ => return Err(badarg()),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match elem.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Ok(())
        }
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(elem, out),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:new/0
// ---------------------------------------------------------------------------

/// `prim_buffer:new() -> prim_buffer()`.
///
/// Allocates an empty byte buffer and returns it as an opaque
/// `Repr::Resource` term. The resource is reference-counted; it is
/// reclaimed automatically when no term references remain (equivalent to
/// OTP's "automatically garbage collected" comment in `prim_buffer.erl`).
///
/// OTP source: `prim_buffer_nif.c` `new_nif`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "new", arity = 0, cost = 1)]
pub fn bif_prim_buffer_new() -> Result<Term, Exception> {
    let resource = PrimBufferResource::new().into_resource_ref();
    Ok(Term::resource(resource))
}

/// Construct the OTP buffer resource at the selected destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "new", arity = 0, cost = 1)]
pub fn bif_prim_buffer_new_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = PrimBufferResource::new().into_resource_ref();
    match call.return_built(args, &[], move |builder| {
        let resource = builder.resource(resource)?;
        builder.select(resource)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_raise(call, selected_install_error(rejection)),
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:size/1
// ---------------------------------------------------------------------------

/// `prim_buffer:size(Buf) -> non_neg_integer()`.
///
/// Returns the number of bytes currently held in the buffer.
///
/// OTP source: `prim_buffer_nif.c` `size_nif` --
/// `total_size = enif_ioq_size(queue) + accumulated_bytes`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "size", arity = 1, cost = 1)]
pub fn bif_prim_buffer_size(buf: Term) -> Result<Term, Exception> {
    with_buf(&buf, |v| Ok(Term::int(v.len() as i64)))
}

/// Read the exact resource's byte count without copying its contents.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "size", arity = 1, cost = 1)]
pub fn bif_prim_buffer_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let size = args.with_term_ref(0, |value| {
        value.with_resource(|resource| {
            resource
                .with_downcast::<PrimBufferResource, _>(|resource| {
                    let bytes = resource
                        .selected
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    u64::try_from(bytes.len).map_err(|_| ExceptionSpec::SystemLimit)
                })
                .unwrap_or(Err(ExceptionSpec::Badarg))
        })
    });
    let size = match size {
        Ok(Ok(Some(Ok(size)))) => size,
        Ok(Ok(Some(Err(reason)))) => return selected_raise(call, reason),
        Ok(Ok(None)) => return selected_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) => return selected_raise(call, ExceptionSpec::RustPanic),
        Err(rejection) => return selected_raise(call, selected_access_error(rejection)),
    };
    match call.return_built(args, &[], move |builder| {
        let size = builder.unsigned_integer(size)?;
        builder.select(size)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_raise(call, selected_install_error(rejection)),
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:copying_read/2
// ---------------------------------------------------------------------------

/// `prim_buffer:copying_read(Buf, Size) -> binary()`.
///
/// Copies `Size` bytes from the front of the buffer, removes them, and
/// returns the bytes as a new binary. Returns `badarg` if `Size` exceeds
/// the buffer's current content.
///
/// OTP source: `prim_buffer_nif.c` `copying_read_nif` --
/// `copy_from_queue` then `enif_ioq_deq`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "copying_read", arity = 2, cost = 1)]
pub fn bif_prim_buffer_copying_read(buf: Term, size: Term) -> Result<Term, Exception> {
    let n = match size.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(badarg()),
    };
    with_buf(&buf, |v| {
        if n > v.len() {
            return Err(badarg());
        }
        let bytes: Vec<u8> = v.drain(..n).collect();
        Ok(Term::binary(bytes))
    })
}

/// Copy a stable prefix in bounded slices, install its binary at the caller
/// destination, then remove those exact bytes under the same resource lock.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "copying_read", arity = 2, cost = 1)]
pub fn bif_prim_buffer_copying_read_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PrimBufferReadSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferReadSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PrimBufferReadSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 | 1 => Some(YieldingRootSeed::Argument(index)),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [buffer, count] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PrimBufferReadContinuation {
            buffer: *buffer,
            count: *count,
            resource: None,
            size: None,
            source_generation: None,
            offset: 0,
            segment_index: 0,
            segment_offset: 0,
            output: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferReadContinuation {
    buffer: YieldingRootId,
    count: YieldingRootId,
    resource: Option<ResourceRef>,
    size: Option<usize>,
    source_generation: Option<u64>,
    offset: usize,
    segment_index: usize,
    segment_offset: usize,
    output: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimBufferReadContinuation {
    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one buffer read slice has bounded work")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn system_limit(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_system_limit()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn restart_copy(&mut self) {
        self.source_generation = None;
        self.offset = 0;
        self.segment_index = 0;
        self.segment_offset = 0;
        self.output.clear();
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        if self.resource.is_none() {
            let Some(resource) = context.resource_ref(self.buffer)? else {
                return Self::badarg(context, work);
            };
            if resource.type_name() != std::any::type_name::<PrimBufferResource>()
                || resource
                    .as_erased_any()
                    .downcast_ref::<PrimBufferResource>()
                    .is_none()
            {
                return Self::badarg(context, work);
            }
            self.resource = Some(resource);
        }
        if self.size.is_none() {
            let size = match context.integer_sign_magnitude(self.count)? {
                dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(size) => size,
                _ => return Self::badarg(context, work),
            };
            let Ok(size) = usize::try_from(size) else {
                return Self::badarg(context, work);
            };
            self.size = Some(size);
        }
        let size = self.size.expect("buffer read validated its count");
        let resource_ref = self
            .resource
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?
            .clone();
        let resource = resource_ref
            .as_erased_any()
            .downcast_ref::<PrimBufferResource>()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;

        loop {
            if work >= PRIM_BUFFER_WRITE_WORK_PER_SLICE {
                return Ok(YieldingBifStep::Yielded {
                    reductions: Self::reductions(work),
                });
            }
            let mut bytes = resource
                .selected
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let generation = bytes.generation;
            if self.source_generation != Some(generation) {
                self.restart_copy();
                self.source_generation = Some(generation);
                work += 4;
            }
            if work >= PRIM_BUFFER_WRITE_WORK_PER_SLICE {
                return Ok(YieldingBifStep::Yielded {
                    reductions: Self::reductions(work),
                });
            }
            if size > bytes.len {
                drop(bytes);
                return Self::badarg(context, work);
            }
            let Some(bits) = size
                .checked_mul(8)
                .and_then(|bits| u64::try_from(bits).ok())
            else {
                drop(bytes);
                return Self::system_limit(context, work);
            };
            if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                drop(bytes);
                return Self::system_limit(context, work);
            }
            if self.offset < size {
                let segment = bytes
                    .segment(self.segment_index)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                if self.segment_offset == segment.len() {
                    self.segment_index += 1;
                    self.segment_offset = 0;
                    work += 1;
                    continue;
                }
                let take = (size - self.offset)
                    .min(segment.len() - self.segment_offset)
                    .min(PRIM_BUFFER_WRITE_WORK_PER_SLICE - work);
                self.output
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                self.output
                    .extend_from_slice(&segment[self.segment_offset..self.segment_offset + take]);
                self.offset += take;
                self.segment_offset += take;
                work += take;
                continue;
            }

            let next_generation = if size == 0 {
                None
            } else {
                let Some(next) = generation.checked_add(1) else {
                    drop(bytes);
                    return Self::system_limit(context, work);
                };
                Some(next)
            };
            let flush_backing = bytes.prepare_flush()?;
            let output = std::mem::take(&mut self.output);
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(output))?;
                builder.select_result(binary)
            });
            let plan = match plan {
                Ok(plan) => plan,
                Err(_) => {
                    self.restart_copy();
                    return Err(YieldingResumeFailure::Build);
                }
            };
            if let Err(error) = context.return_prepared_term_plan(plan) {
                self.restart_copy();
                return Err(error);
            }
            bytes.commit_flush(flush_backing);
            bytes.discard_prefix(size);
            if let Some(generation) = next_generation {
                bytes.generation = generation;
            }
            return Ok(YieldingBifStep::Complete {
                reductions: Self::reductions(work),
            });
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PrimBufferReadContinuation {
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

// ---------------------------------------------------------------------------
// prim_buffer:write/2
// ---------------------------------------------------------------------------

/// `prim_buffer:write(Buf, IOData) -> ok`.
///
/// Appends `IOData` (a binary or iolist) to the end of the buffer.
///
/// OTP source: `prim_buffer_nif.c` `write_nif` --
/// `enif_inspect_iovec` + `enif_ioq_enqv`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "write", arity = 2, cost = 1)]
pub fn bif_prim_buffer_write(buf: Term, iodata: Term) -> Result<Term, Exception> {
    let bytes = flatten_iodata(&iodata)?;
    with_buf(&buf, |v| {
        v.extend_from_slice(&bytes);
        Ok(atom_ok())
    })
}

/// OTP's NIF accepts a flat, proper list of byte-aligned binaries. It
/// validates and appends up to 64 list elements before scheduling the tail.
/// A later bad element therefore leaves earlier complete chunks in the buffer.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "write", arity = 2, cost = 1)]
pub fn bif_prim_buffer_write_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PrimBufferWriteSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferWriteSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PrimBufferWriteSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 | 1 => Some(YieldingRootSeed::Argument(index)),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [buffer, source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PrimBufferWriteContinuation {
            buffer: *buffer,
            source: *source,
            resource: None,
            cursor: None,
            head: None,
            binary: None,
            chunk: Vec::new(),
            active: Vec::new(),
            chunk_len: 0,
            elements: 0,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
const PRIM_BUFFER_WRITE_WORK_PER_SLICE: usize = 32_000;

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferWriteContinuation {
    buffer: YieldingRootId,
    source: YieldingRootId,
    resource: Option<ResourceRef>,
    cursor: Option<YieldingRootId>,
    head: Option<YieldingRootId>,
    binary: Option<(usize, usize)>,
    chunk: Vec<Arc<[u8]>>,
    active: Vec<u8>,
    chunk_len: usize,
    elements: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimBufferWriteContinuation {
    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one buffer write slice has bounded work")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn system_limit(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_system_limit()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn commit_chunk(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
        final_chunk: bool,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let resource = self
            .resource
            .as_ref()
            .and_then(|resource| {
                resource
                    .as_erased_any()
                    .downcast_ref::<PrimBufferResource>()
            })
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let mut bytes = resource
            .selected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let prepared = match bytes.prepare_append(&self.chunk, self.chunk_len) {
            Ok(prepared) => prepared,
            Err(YieldingResumeFailure::Build) => {
                drop(bytes);
                return Self::system_limit(context, work);
            }
            Err(error) => return Err(error),
        };
        if final_chunk {
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
                debug_assert!(roots.is_empty());
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            context.return_prepared_term_plan(plan)?;
        }
        if let Some(prepared) = prepared {
            bytes.commit_append(&self.chunk, prepared);
        }
        self.chunk.clear();
        self.chunk_len = 0;
        self.elements = 0;
        Ok(if final_chunk {
            YieldingBifStep::Complete {
                reductions: Self::reductions(work),
            }
        } else {
            YieldingBifStep::Yielded {
                reductions: Self::reductions(work),
            }
        })
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        if self.resource.is_none() {
            let Some(resource) = context.resource_ref(self.buffer)? else {
                return Self::badarg(context, work);
            };
            if resource.type_name() != std::any::type_name::<PrimBufferResource>()
                || resource
                    .as_erased_any()
                    .downcast_ref::<PrimBufferResource>()
                    .is_none()
            {
                return Self::badarg(context, work);
            }
            self.resource = Some(resource);
        }
        if self.cursor.is_none() {
            self.cursor = Some(context.retain_root(self.source)?);
        }
        let cursor = self.cursor.expect("buffer write retained its cursor");
        loop {
            if work >= PRIM_BUFFER_WRITE_WORK_PER_SLICE {
                return Ok(YieldingBifStep::Yielded {
                    reductions: Self::reductions(work),
                });
            }

            if self.elements == 64 {
                if self.head.is_none() {
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Nil => return self.commit_chunk(context, work, true),
                        YieldingListCell::Improper => return Self::badarg(context, work),
                        YieldingListCell::Cons { head } => self.head = Some(head),
                    }
                }
                return self.commit_chunk(context, work, false);
            }

            if self.head.is_none() {
                match context.pop_list_root(cursor)? {
                    YieldingListCell::Nil => return self.commit_chunk(context, work, true),
                    YieldingListCell::Improper => return Self::badarg(context, work),
                    YieldingListCell::Cons { head } => self.head = Some(head),
                }
                work += 4;
                continue;
            }
            let head = self.head.expect("buffer write retained a binary head");
            if self.binary.is_none() {
                let Some(len) = context.binary_len(head)? else {
                    return Self::badarg(context, work);
                };
                self.binary = Some((len, 0));
                work += 4;
                continue;
            }
            let (len, offset) = self.binary.expect("buffer write classified a binary");
            if offset == len {
                self.chunk
                    .try_reserve(1)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                context.release_root(head)?;
                self.chunk.push(Arc::from(std::mem::take(&mut self.active)));
                self.head = None;
                self.binary = None;
                self.elements += 1;
                work += 4;
                continue;
            }
            let take = (len - offset).min(PRIM_BUFFER_WRITE_WORK_PER_SLICE - work);
            self.active
                .try_reserve(take)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let before = self.active.len();
            match context.with_binary_window(head, offset, take, |window| {
                self.active.extend_from_slice(window);
            }) {
                Ok(Some(())) => {
                    self.binary = Some((len, offset + take));
                    self.chunk_len += take;
                }
                Ok(None) => {
                    self.active.truncate(before);
                    return Err(YieldingResumeFailure::Projection);
                }
                Err(error) => {
                    self.active.truncate(before);
                    return Err(error);
                }
            }
            work += take;
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PrimBufferWriteContinuation {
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

// ---------------------------------------------------------------------------
// prim_buffer:skip/2
// ---------------------------------------------------------------------------

/// `prim_buffer:skip(Buf, Size) -> ok`.
///
/// Discards `Size` bytes from the front of the buffer without returning
/// them. Returns `badarg` if `Size` exceeds the buffer length.
///
/// OTP source: `prim_buffer_nif.c` `skip_nif` -- `enif_ioq_deq`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "skip", arity = 2, cost = 1)]
pub fn bif_prim_buffer_skip(buf: Term, size: Term) -> Result<Term, Exception> {
    let n = match size.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(badarg()),
    };
    with_buf(&buf, |v| {
        if n > v.len() {
            return Err(badarg());
        }
        v.drain(..n);
        Ok(atom_ok())
    })
}

/// Remove bytes only after the fixed `ok` destination has been prepared.
/// OTP accepts an unsigned 64-bit count and rejects any count past the end.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "skip", arity = 2, cost = 1)]
pub fn bif_prim_buffer_skip_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PrimBufferSkipSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferSkipSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PrimBufferSkipSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [buffer, count] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PrimBufferSkipContinuation {
            buffer: *buffer,
            count: *count,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferSkipContinuation {
    buffer: YieldingRootId,
    count: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PrimBufferSkipContinuation {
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

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimBufferSkipContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let Some(resource_ref) = context.resource_ref(self.buffer)? else {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        };
        if resource_ref.type_name() != std::any::type_name::<PrimBufferResource>() {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }
        let resource = resource_ref
            .as_erased_any()
            .downcast_ref::<PrimBufferResource>()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let size = match context.integer_sign_magnitude(self.count)? {
            dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(size) => size,
            _ => {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions: 0 });
            }
        };
        let mut state = resource
            .selected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let flush_backing = state.prepare_flush()?;
        if size > state.len as u64 {
            context.raise_badarg()?;
            state.commit_flush(flush_backing);
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let size = usize::try_from(size).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        let next_generation = if size == 0 {
            None
        } else {
            let Some(next) = state.generation.checked_add(1) else {
                drop(state);
                context.raise_system_limit()?;
                return Ok(YieldingBifStep::Complete { reductions: 1 });
            };
            Some(next)
        };
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(ok)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        state.commit_flush(flush_backing);
        state.discard_prefix(size);
        if let Some(generation) = next_generation {
            state.generation = generation;
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:find_byte_index/2
// ---------------------------------------------------------------------------

/// `prim_buffer:find_byte_index(Buf, Byte) -> {ok, Index} | not_found`.
///
/// Searches the buffer for the first occurrence of `Byte` (0..=255).
/// Returns `{ok, Index}` with the zero-based byte offset on success, or
/// `not_found` if the byte is absent. Returns `badarg` if `Byte` is
/// outside 0..=255.
///
/// OTP source: `prim_buffer_nif.c` `find_nif` --
/// `memchr` across the iovec segments.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "find_byte_index", arity = 2, cost = 1)]
pub fn bif_prim_buffer_find_byte_index(buf: Term, needle: Term) -> Result<Term, Exception> {
    let byte = match needle.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => n as u8,
        _ => return Err(badarg()),
    };
    with_buf(&buf, |v| match v.iter().position(|&b| b == byte) {
        Some(idx) => Ok(Term::tuple(vec![
            {
                static OK: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
                let a = OK
                    .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok atom"))
                    .clone();
                Term::atom(a)
            },
            Term::int(idx as i64),
        ])),
        None => Ok(atom_not_found()),
    })
}

/// Scan the source iovec in bounded slices. OTP runs the same memchr search
/// on a dirty CPU scheduler for buffers at least one MiB long.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "find_byte_index", arity = 2, cost = 1)]
pub fn bif_prim_buffer_find_byte_index_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PrimBufferFindSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferFindSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PrimBufferFindSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [buffer, needle] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PrimBufferFindContinuation {
            buffer: *buffer,
            needle: *needle,
            resource: None,
            source_generation: None,
            segment_index: 0,
            segment_offset: 0,
            byte_offset: 0,
            pending: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferFindContinuation {
    buffer: YieldingRootId,
    needle: YieldingRootId,
    resource: Option<ResourceRef>,
    source_generation: Option<u64>,
    segment_index: usize,
    segment_offset: usize,
    byte_offset: usize,
    /// Outer None means scanning; inner None is the installed not_found value.
    pending: Option<Option<usize>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimBufferFindContinuation {
    fn reset_scan(&mut self, generation: u64) {
        self.source_generation = Some(generation);
        self.segment_index = 0;
        self.segment_offset = 0;
        self.byte_offset = 0;
        self.pending = None;
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.resource.is_none() {
            let Some(resource) = context.resource_ref(self.buffer)? else {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions: 0 });
            };
            if resource.type_name() != std::any::type_name::<PrimBufferResource>() {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions: 0 });
            }
            self.resource = Some(resource);
        }
        let needle = match context.integer_sign_magnitude(self.needle)? {
            dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(value)
                if value <= i32::MAX as u64 =>
            {
                Some(value)
            }
            dreamvm_term::RegionSetIntegerSignMagnitude::Negative(value)
                if value <= (i32::MAX as u64) + 1 =>
            {
                None
            }
            _ => {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions: 0 });
            }
        };
        let resource_ref = self
            .resource
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let resource = resource_ref
            .as_erased_any()
            .downcast_ref::<PrimBufferResource>()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let mut state = resource
            .selected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if needle.is_none_or(|value| value > 255) {
            let flush_backing = state.prepare_flush()?;
            context.raise_badarg()?;
            state.commit_flush(flush_backing);
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let needle = needle.expect("byte range checked") as u8;
        if self.source_generation != Some(state.generation) {
            self.reset_scan(state.generation);
        }
        let mut work = 0usize;
        while self.pending.is_none() && work < PRIM_BUFFER_WRITE_WORK_PER_SLICE {
            let Some(segment) = state.segment(self.segment_index) else {
                self.pending = Some(None);
                break;
            };
            if self.segment_offset == segment.len() {
                self.segment_index += 1;
                self.segment_offset = 0;
                work += 1;
                continue;
            }
            let take =
                (segment.len() - self.segment_offset).min(PRIM_BUFFER_WRITE_WORK_PER_SLICE - work);
            let window = &segment[self.segment_offset..self.segment_offset + take];
            if let Some(relative) = window.iter().position(|byte| *byte == needle) {
                self.pending = Some(Some(
                    self.byte_offset
                        .checked_add(relative)
                        .ok_or(YieldingResumeFailure::Build)?,
                ));
                work += relative + 1;
            } else {
                self.segment_offset += take;
                self.byte_offset = self
                    .byte_offset
                    .checked_add(take)
                    .ok_or(YieldingResumeFailure::Build)?;
                work += take;
            }
        }
        let Some(found) = self.pending else {
            return Ok(YieldingBifStep::Yielded {
                reductions: u32::try_from(work.div_ceil(32))
                    .expect("one buffer find slice has bounded work"),
            });
        };
        let flush_backing = state.prepare_flush()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = if let Some(index) = found {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let index = builder.unsigned_integer(index as u64)?;
                builder.tuple(&[ok, index])?
            } else {
                builder.atom(erly_symbols::Atom::known("not_found"))?
            };
            builder.select_result(result)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        state.commit_flush(flush_backing);
        Ok(YieldingBifStep::Complete {
            reductions: u32::try_from(work.div_ceil(32))
                .expect("one buffer find slice has bounded work"),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PrimBufferFindContinuation {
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

// ---------------------------------------------------------------------------
// prim_buffer:peek_head/1
// ---------------------------------------------------------------------------

/// `prim_buffer:peek_head(Buf) -> binary()`.
///
/// Returns the bytes at the front of the buffer as a binary without
/// consuming them (the buffer size is unchanged). Returns `badarg` if the
/// buffer is empty.
///
/// OTP source: `prim_buffer_nif.c` `peek_head_nif` --
/// `enif_ioq_peek_head` returns the first iovec segment without dequeuing.
/// The selected resource retains the front iovec segment's backing extent.
///
/// Called by `prim_buffer:read_iovec/2` (which is called by
/// `prim_file:read_line/1`) to obtain the head segment size before
/// deciding whether to copy or extract a sub-binary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "peek_head", arity = 1, cost = 1)]
pub fn bif_prim_buffer_peek_head(buf: Term) -> Result<Term, Exception> {
    with_buf(&buf, |v| {
        if v.is_empty() {
            // OTP: enif_ioq_peek_head fails on an empty queue -> badarg.
            return Err(badarg());
        }
        Ok(Term::binary(v.clone()))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "peek_head", arity = 1, cost = 1)]
pub fn bif_prim_buffer_peek_head_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PrimBufferPeekSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferPeekSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PrimBufferPeekSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [buffer] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PrimBufferPeekContinuation { buffer: *buffer }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferPeekContinuation {
    buffer: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PrimBufferPeekContinuation {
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

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimBufferPeekContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let Some(resource_ref) = context.resource_ref(self.buffer)? else {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        };
        if resource_ref.type_name() != std::any::type_name::<PrimBufferResource>() {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }
        let resource = resource_ref
            .as_erased_any()
            .downcast_ref::<PrimBufferResource>()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let mut state = resource
            .selected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.len == 0 {
            drop(state);
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }
        let flush_backing = state.prepare_flush()?;
        let (backing, offset) = if let Some(front) = state.queue.front() {
            (Arc::clone(&front.backing), front.offset)
        } else {
            (
                Arc::clone(flush_backing.as_ref().expect("nonempty buffer has a head")),
                0,
            )
        };
        let len = backing.len() - offset;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let binary = builder.shared_binary_window(backing, offset, len)?;
            builder.select_result(binary)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        state.commit_flush(flush_backing);
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:try_lock/1
// ---------------------------------------------------------------------------

/// `prim_buffer:try_lock(Buf) -> acquired | busy`.
///
/// Attempts to take a unique advisory lock on the buffer. Returns `acquired`
/// if the lock was free and is now held, or `busy` if already locked.
///
/// OTP source: `prim_buffer_nif.c` `trylock_nif` --
/// CAS(`external_lock`, 0 -> 1); returns `acquired` on success, `busy`
/// when the lock is already held (CAS returns old value 1).
///
/// The lock is advisory and separate from the Mutex guarding the buffer
/// bytes. Callers use it to serialise concurrent accessors that each hold
/// a reference to the same buffer resource.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "try_lock", arity = 1, cost = 1)]
pub fn bif_prim_buffer_try_lock(buf: Term) -> Result<Term, Exception> {
    let res = as_prim_buffer(&buf)?;
    // compare_exchange: expected=false (unlocked), new=true (locked).
    // Ordering mirrors OTP's acquire fence on the CAS.
    match res
        .external_lock
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
    {
        Ok(_) => Ok(atom_acquired()),
        Err(_) => Ok(atom_busy()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "try_lock", arity = 1, cost = 1)]
pub fn bif_prim_buffer_try_lock_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PrimBufferTryLockSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferTryLockSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for PrimBufferTryLockSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [buffer] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PrimBufferTryLockContinuation { buffer: *buffer }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimBufferTryLockContinuation {
    buffer: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for PrimBufferTryLockContinuation {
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

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimBufferTryLockContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let Some(resource_ref) = context.resource_ref(self.buffer)? else {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        };
        if resource_ref.type_name() != std::any::type_name::<PrimBufferResource>() {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }
        let resource = resource_ref
            .as_erased_any()
            .downcast_ref::<PrimBufferResource>()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        // Serializing selected advisory access with the resource mutex keeps
        // the observed state stable through destination admission.
        let _state = resource
            .selected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let locked = resource.external_lock.load(Ordering::Relaxed);
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = builder.atom(erly_symbols::Atom::known(if locked {
                "busy"
            } else {
                "acquired"
            }))?;
            builder.select_result(result)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        if !locked {
            resource.external_lock.store(true, Ordering::Relaxed);
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:unlock/1
// ---------------------------------------------------------------------------

/// `prim_buffer:unlock(Buf) -> ok`.
///
/// Releases the advisory lock. Returns `ok` on success. Raises an
/// `error:lock_order_violation` exception if the buffer was not locked.
///
/// OTP source: `prim_buffer_nif.c` `unlock_nif` --
/// CAS(`external_lock`, 1 -> 0); raises `lock_order_violation` when the
/// CAS fails (old value was 0, meaning the lock was already released).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "unlock", arity = 1, cost = 1)]
pub fn bif_prim_buffer_unlock(buf: Term) -> Result<Term, Exception> {
    let res = as_prim_buffer(&buf)?;
    // compare_exchange: expected=true (locked), new=false (unlocked).
    // Ordering mirrors OTP's release fence on the CAS.
    match res
        .external_lock
        .compare_exchange(true, false, Ordering::Release, Ordering::Relaxed)
    {
        Ok(_) => Ok(atom_ok()),
        Err(_) => Err(exception_lock_order_violation()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "unlock", arity = 1, cost = 1)]
pub fn bif_prim_buffer_unlock_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let result = args.with_term_ref(0, |value| {
        value.with_resource(|resource| {
            resource.with_downcast::<PrimBufferResource, _>(|resource| {
                let _state = resource
                    .selected
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if !resource.external_lock.load(Ordering::Relaxed) {
                    return Err(ExceptionSpec::ErrorName("lock_order_violation"));
                }
                let outcome = call
                    .return_prepared_atom(args, erly_symbols::Atom::known("ok"))
                    .map_err(selected_install_error)?;
                resource.external_lock.store(false, Ordering::Relaxed);
                Ok(outcome)
            })
        })
    });
    match result {
        Ok(Ok(Some(Some(Ok(outcome))))) => outcome,
        Ok(Ok(Some(Some(Err(reason))))) => selected_raise(call, reason),
        Ok(Ok(Some(None))) | Ok(Ok(None)) => selected_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
            selected_raise(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) => selected_raise(call, ExceptionSpec::RustPanic),
        Err(rejection) => selected_raise(call, selected_access_error(rejection)),
    }
}
