//! `prim_buffer` NIF surface (v0.6).
//!
//! OTP's `prim_buffer` module is a mutable byte buffer backed by a C NIF
//! (`erts/preloaded/src/prim_buffer.erl` +
//! `erts/emulator/nifs/common/prim_buffer_nif.c`). It exists to break out
//! buffering logic from NIF/driver code, and is the substrate under
//! `file:read_line/1` and other buffered I/O paths.
//!
//! DREAM wraps the buffer state in a `Mutex<Vec<u8>>` behind a
//! `Repr::Resource` term. The Mutex is required by `ErasedResource`'s
//! Send+Sync bounds; in practice DREAM is single-scheduler so there is no
//! contention.
//!
//! ## NIFs implemented
//!
//! | NIF                            | OTP NIF name       |
//! |--------------------------------|--------------------|
//! | `prim_buffer:new/0`            | `new_nif`          |
//! | `prim_buffer:size/1`           | `size_nif`         |
//! | `prim_buffer:copying_read/2`   | `copying_read_nif` |
//! | `prim_buffer:write/2`          | `write_nif`        |
//! | `prim_buffer:skip/2`           | `skip_nif`         |
//! | `prim_buffer:wipe/1`           | Erlang: skip(Buf, size(Buf)) |
//! | `prim_buffer:find_byte_index/2`| `find_nif`         |
//!
//! OTP sources:
//! - `erts/preloaded/src/prim_buffer.erl`
//! - `erts/emulator/nifs/common/prim_buffer_nif.c`

use std::any::Any;
use std::sync::{Arc, Mutex};

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};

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

// ---------------------------------------------------------------------------
// PrimBufferResource -- the backing growable byte buffer
// ---------------------------------------------------------------------------

/// A growable byte buffer, stored as a `Repr::Resource` term.
///
/// OTP's NIF backing is an iovec queue with a write accumulator
/// (`buffer_data_t`). DREAM simplifies to a single `Vec<u8>` which is
/// semantically equivalent for the pure byte-stream operations used by
/// `file:read_line/1` and similar. The Mutex satisfies `ErasedResource`'s
/// `Send + Sync` requirement; single-scheduler DREAM sees no contention.
struct PrimBufferResource {
    buf: Mutex<Vec<u8>>,
}

impl PrimBufferResource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            buf: Mutex::new(Vec::new()),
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

/// Borrow the locked `Vec<u8>` from a `prim_buffer` resource term.
///
/// Validates the `Repr::Resource` type name and downcasts; returns
/// `badarg` on any mismatch.
fn with_buf<F, R>(term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&mut Vec<u8>) -> Result<R, Exception>,
{
    let Repr::Resource(r) = &term.0 else {
        return Err(badarg());
    };
    if r.type_name() != std::any::type_name::<PrimBufferResource>() {
        return Err(badarg());
    }
    let res = r
        .as_erased_any()
        .downcast_ref::<PrimBufferResource>()
        .ok_or_else(badarg)?;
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
    match &term.0 {
        Repr::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        Repr::Nil | Repr::Cons(_) => append_iolist(term, out),
        _ => Err(badarg()),
    }
}

fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cursor = list;
    loop {
        match &cursor.0 {
            Repr::Nil => return Ok(()),
            Repr::Cons(cell) => {
                let (head, tail) = cell.as_ref();
                append_iolist_elem(head, out)?;
                cursor = tail;
            }
            Repr::Binary(v) => {
                out.extend_from_slice(v);
                return Ok(());
            }
            _ => return Err(badarg()),
        }
    }
}

fn append_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match &elem.0 {
        Repr::Int(n) if (0..=255).contains(n) => {
            out.push(*n as u8);
            Ok(())
        }
        Repr::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        Repr::Nil | Repr::Cons(_) => append_iolist(elem, out),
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
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "new", arity = 0, cost = 1)]
pub fn bif_prim_buffer_new() -> Result<Term, Exception> {
    let resource = PrimBufferResource::new().into_resource_ref();
    Ok(Term(Repr::Resource(resource)))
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
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "size", arity = 1, cost = 1)]
pub fn bif_prim_buffer_size(buf: Term) -> Result<Term, Exception> {
    with_buf(&buf, |v| Ok(Term(Repr::Int(v.len() as i64))))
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
    let n = match &size.0 {
        Repr::Int(n) if *n >= 0 => *n as usize,
        _ => return Err(badarg()),
    };
    with_buf(&buf, |v| {
        if n > v.len() {
            return Err(badarg());
        }
        let bytes: Vec<u8> = v.drain(..n).collect();
        Ok(Term(Repr::Binary(bytes)))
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
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "skip", arity = 2, cost = 1)]
pub fn bif_prim_buffer_skip(buf: Term, size: Term) -> Result<Term, Exception> {
    let n = match &size.0 {
        Repr::Int(n) if *n >= 0 => *n as usize,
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

// ---------------------------------------------------------------------------
// prim_buffer:wipe/1
// ---------------------------------------------------------------------------

/// `prim_buffer:wipe(Buf) -> ok`.
///
/// Clears all bytes from the buffer. Equivalent to
/// `prim_buffer:skip(Buf, prim_buffer:size(Buf))` as defined in OTP's
/// Erlang layer (`prim_buffer.erl` `wipe/1`). DREAM exposes it as a direct
/// NIF for efficiency.
#[dreamvm_bif_macro::bif(module = "prim_buffer", name = "wipe", arity = 1, cost = 1)]
pub fn bif_prim_buffer_wipe(buf: Term) -> Result<Term, Exception> {
    with_buf(&buf, |v| {
        v.clear();
        Ok(atom_ok())
    })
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
#[dreamvm_bif_macro::bif(
    module = "prim_buffer",
    name = "find_byte_index",
    arity = 2,
    cost = 1
)]
pub fn bif_prim_buffer_find_byte_index(buf: Term, needle: Term) -> Result<Term, Exception> {
    let byte = match &needle.0 {
        Repr::Int(n) if (0..=255).contains(n) => *n as u8,
        _ => return Err(badarg()),
    };
    with_buf(&buf, |v| {
        match v.iter().position(|&b| b == byte) {
            Some(idx) => Ok(Term(Repr::Tuple(vec![
                {
                    static OK: std::sync::OnceLock<erly_symbols::Atom> =
                        std::sync::OnceLock::new();
                    let a = OK
                        .get_or_init(|| {
                            erly_symbols::Atom::from_utf8(b"ok").expect("ok atom")
                        })
                        .clone();
                    Term::atom(a)
                },
                Term(Repr::Int(idx as i64)),
            ]))),
            None => Ok(atom_not_found()),
        }
    })
}
