//! `prim_buffer` NIF surface.
//!
//! OTP's `prim_buffer` module is a mutable byte buffer backed by a C NIF. It
//! exists to break out buffering logic from NIF and driver code, and is the
//! substrate under `file:read_line/1` and other buffered I/O paths.
//!
//! DREAM wraps the buffer state in a `Mutex<Vec<u8>>` behind a
//! `Repr::Resource` term. The Mutex is required by `ErasedResource`'s
//! `Send + Sync` bounds and serializes byte-buffer access when the resource is
//! shared between processes on different physical schedulers or host threads.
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermIntegerSignMagnitude,
};
use dreamvm_error::Exception;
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
/// OTP's NIF backing is an iovec queue with a write accumulator
/// (`buffer_data_t`). DREAM simplifies to a single `Vec<u8>` which is
/// semantically equivalent for the pure byte-stream operations used by
/// `file:read_line/1` and similar. The Mutex satisfies `ErasedResource`'s
/// `Send + Sync` requirement and protects the byte queue across scheduler
/// threads.
///
/// `external_lock` mirrors OTP's `buffer_data_t.external_lock` atomic:
/// an advisory mutex used by callers of `try_lock/1` and `unlock/1`,
/// separate from the Mutex guarding the buffer bytes. `false` = unlocked,
/// `true` = locked (OTP: `0` / `1`).
struct PrimBufferResource {
    buf: Mutex<Vec<u8>>,
    /// Advisory lock mirroring OTP's `external_lock` atomic.
    /// `false` = unlocked, `true` = locked.
    external_lock: AtomicBool,
}

impl PrimBufferResource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            buf: Mutex::new(Vec::new()),
            external_lock: AtomicBool::new(false),
        })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<PrimBufferResource>())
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

fn flatten_iodata(term: &Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    append_iodata(term, &mut out)?;
    Ok(out)
}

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
                        .buf
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    u64::try_from(bytes.len()).map_err(|_| ExceptionSpec::SystemLimit)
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

// ---------------------------------------------------------------------------
// prim_buffer:write/2
// ---------------------------------------------------------------------------

/// `prim_buffer:write(Buf, IOData) -> ok`.
///
/// Appends `IOData` (a binary or iolist) to the end of the buffer.
///
/// OTP source: `prim_buffer_nif.c` `write_nif` --
/// `enif_inspect_iovec` + `enif_ioq_enqv`.
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "write", arity = 2, cost = 1)]
pub fn bif_prim_buffer_write(buf: Term, iodata: Term) -> Result<Term, Exception> {
    let bytes = flatten_iodata(&iodata)?;
    with_buf(&buf, |v| {
        v.extend_from_slice(&bytes);
        Ok(atom_ok())
    })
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
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let size = args.with_term_ref(1, |value| value.integer_sign_magnitude());
    let size = match size {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(size))) => size,
        Ok(Ok(_)) => return selected_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) => return selected_raise(call, ExceptionSpec::RustPanic),
        Err(rejection) => return selected_raise(call, selected_access_error(rejection)),
    };
    let result = args.with_term_ref(0, |value| {
        value.with_resource(|resource| {
            resource.with_downcast::<PrimBufferResource, _>(|resource| {
                let mut bytes = resource
                    .buf
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let size = usize::try_from(size).map_err(|_| ExceptionSpec::Badarg)?;
                if size > bytes.len() {
                    return Err(ExceptionSpec::Badarg);
                }
                let outcome = call
                    .return_prepared_atom(args, erly_symbols::Atom::known("ok"))
                    .map_err(selected_install_error)?;
                drop(bytes.drain(..size));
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
/// DREAM's flat `Vec<u8>` is a single iovec segment, so peek_head returns
/// the entire buffer content as a binary.
///
/// Called by `prim_buffer:read_iovec/2` (which is called by
/// `prim_file:read_line/1`) to obtain the head segment size before
/// deciding whether to copy or extract a sub-binary.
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
