//! `prim_file:pread/{2,3}` and `prim_file:pwrite/{2,3}`.
//!
//! ## OTP contracts
//!
//! ### pread/3
//! `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
//! Reads up to `Size` bytes at the absolute byte offset `Offset`, without
//! advancing the file's seek position. Returns `eof` when `Offset` is at or
//! beyond EOF. OTP reference: `prim_file.erl:336` `pread/3` -> `pread_nif/3`.
//!
//! ### pread/2
//! `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
//! Multi-position read: `LocNums` is `[{Offset, Size}]`. Each pair is read
//! independently; individual `eof` results become the atom `eof` in the result
//! list; the first I/O error aborts the whole call. OTP reference:
//! `prim_file.erl:344` `pread/2` -> `pread_list/3`.
//!
//! ### pwrite/3
//! `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
//! Writes `IOData` at absolute byte offset `Offset` without moving the seek
//! position. OTP reference: `prim_file.erl:370` `pwrite/3` -> `pwrite_nif/3`.
//!
//! ### pwrite/2
//! `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
//! Multi-position write: `LocBytes` is `[{Offset, IOData}]`. Writes each pair
//! in order; on failure returns `{error, {SuccessCount, Reason}}`. OTP
//! reference: `prim_file.erl:393` `pwrite/2` -> `pwrite_list/3`.
//!
//! ## Async dispatch
//!
//! Positioned reads and writes can block on slow/remote storage. All four
//! variants use `NativeOutcome::Trap(future)` per the established pattern from
//! `sendfile.rs` / `copy.rs`.

use std::fs::File;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::iolist::flatten_iolist;

// ---------------------------------------------------------------------------
// prim_file:pread/3
// ---------------------------------------------------------------------------

/// `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:336`.
pub(crate) fn pread3(
    fd_term: &Term,
    offset_term: &Term,
    size_term: &Term,
) -> Result<NativeOutcome, Exception> {
    // Offset may exceed the i61 immediate range (boxed bignum); OTP accepts a
    // large integer offset (ADR 0013). Size stays Int-only: a read size beyond
    // i61 is an unallocatable >1 EB request that both OTP (system_limit) and
    // DREAM reject -- never a real value.
    // A malformed Offset/Size is the VALUE {error, badarg}, not a raise -- OTP's
    // prim_file:pread/3 catches badarg (see badarg_value). A *negative* integer
    // offset is NOT badarg: it casts to a large u64 and the pread(2) syscall
    // returns EINVAL -> {error, einval}, matching position/2 (probed OTP 29.0.1:
    // prim_file:pread(Fd, -1, 2) -> {error, einval}).
    let Some(offset) = crate::signed_offset_arg(offset_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };
    let offset = offset as u64;
    let size: usize = match size_term.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Ok(NativeOutcome::Return(badarg_value())),
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let Some(file) = clone_file(handle)? else {
        return Ok(NativeOutcome::Return(closed_einval_term()));
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pread_once(&file, offset, size))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Single positioned read: `pread(2)` at `offset`, up to `size` bytes.
///
/// Returns `eof` when zero bytes are read (at or past EOF),
/// `{ok, Binary}` for a partial or full read, `{error, Reason}` on I/O error.
/// Retries on `EINTR`.
fn blocking_pread_once(file: &File, offset: u64, size: usize) -> Term {
    use rustix::io::{Errno, pread};
    use std::os::unix::io::AsFd;

    if size == 0 {
        return ok_binary(vec![]);
    }

    let mut buf = vec![0u8; size];
    loop {
        match pread(file.as_fd(), &mut buf[..], offset) {
            Ok(0) => return atom_eof(),
            Ok(n) => {
                buf.truncate(n);
                return ok_binary(buf);
            }
            Err(Errno::INTR) => continue,
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:pread/2
// ---------------------------------------------------------------------------

/// `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:344` + `pread_list/3`.
/// Each `{Offset, Size}` pair is read independently; individual EOF becomes
/// the atom `eof` in the result list; the first I/O error aborts the call.
pub(crate) fn pread2(fd_term: &Term, loc_nums_term: &Term) -> Result<NativeOutcome, Exception> {
    // Parse the [{Offset, Size}] list eagerly to catch shape errors before the
    // async task runs. A bad shape is the VALUE {error, badarg}, not a raise --
    // OTP's prim_file:pread/2 catches badarg (see badarg_value).
    let Some(pairs) = parse_loc_nums(loc_nums_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let Some(file) = clone_file(handle)? else {
        return Ok(NativeOutcome::Return(closed_einval_term()));
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pread_list(&file, &pairs))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Parse `[{Offset :: non_neg_integer(), Size :: non_neg_integer()}]`.
///
/// Returns `None` on any shape error; the caller turns that into the VALUE
/// `{error, badarg}` rather than raising (OTP's `catch error:badarg` guard).
fn parse_loc_nums(term: &Term) -> Option<Vec<(u64, usize)>> {
    let mut pairs = Vec::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let ReprView::Tuple(elems) = cell_h.view() else {
                    return None;
                };
                if elems.len() != 2 {
                    return None;
                }
                let offset = crate::unsigned_offset_arg(&elems[0])?;
                let size = match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => n as usize,
                    _ => return None,
                };
                pairs.push((offset, size));
                cur = cell_t;
            }
            _ => return None,
        }
    }
    Some(pairs)
}

/// Execute the pread list: each pair independently; first error aborts.
///
/// OTP `pread_list/3` (`prim_file.erl:358`): individual eof becomes the atom
/// `eof` in the accumulator; `{error, Reason}` from any call returns immediately.
fn blocking_pread_list(file: &File, pairs: &[(u64, usize)]) -> Term {
    use rustix::io::{Errno, pread};
    use std::os::unix::io::AsFd;

    let mut results: Vec<Term> = Vec::with_capacity(pairs.len());

    for &(offset, size) in pairs {
        if size == 0 {
            results.push(ok_binary(vec![]));
            continue;
        }
        let mut buf = vec![0u8; size];
        let read_result = loop {
            match pread(file.as_fd(), &mut buf[..], offset) {
                Ok(0) => break Ok(None), // eof
                Ok(n) => {
                    buf.truncate(n);
                    break Ok(Some(buf));
                }
                Err(Errno::INTR) => continue,
                Err(e) => break Err(e),
            }
        };
        match read_result {
            Ok(None) => results.push(atom_eof()),
            Ok(Some(data)) => results.push(Term::binary(data)),
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }

    // Build `{ok, [Result, ...]}`.
    let list = proper_list(results);
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        list,
    ])
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/3
// ---------------------------------------------------------------------------

/// `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:370`.
pub(crate) fn pwrite3(
    fd_term: &Term,
    offset_term: &Term,
    data_term: &Term,
) -> Result<NativeOutcome, Exception> {
    // A malformed Offset/Data is the VALUE {error, badarg}, not a raise -- OTP's
    // prim_file:pwrite/3 catches badarg (see badarg_value). A *negative* integer
    // offset is NOT badarg: it casts to a large u64 and the pwrite(2) syscall
    // returns EINVAL -> {error, einval} (probed OTP 29.0.1:
    // prim_file:pwrite(Fd, -1, <<"x">>) -> {error, einval}).
    let Some(offset) = crate::signed_offset_arg(offset_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };
    let offset = offset as u64;
    let Some(data) = flatten_iolist(data_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let Some(file) = clone_file(handle)? else {
        return Ok(NativeOutcome::Return(closed_einval_term()));
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pwrite_loop(&file, offset, &data))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Blocking pwrite loop: retries short writes until all bytes are written.
///
/// OTP's `pwrite_nif` issues a single `pwrite(2)` and returns
/// `{continue, BytesWritten, Remainder}` on short writes; `pwrite_plain` loops.
/// DREAM consolidates the loop here so the blocking task captures the whole
/// operation in one spawn.
fn blocking_pwrite_loop(file: &File, mut offset: u64, data: &[u8]) -> Term {
    use rustix::io::pwrite;
    use std::os::unix::io::AsFd;

    let mut written = 0usize;
    while written < data.len() {
        match pwrite(file.as_fd(), &data[written..], offset) {
            Ok(0) => {
                // Zero-byte pwrite on a non-empty slice should not happen on
                // regular files; treat as ENOSPC to match OTP's error path.
                return error_term(Atom::from_utf8(b"enospc").expect("posix atom"));
            }
            Ok(n) => {
                written += n;
                offset += n as u64;
            }
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }
    atom_ok()
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/2
// ---------------------------------------------------------------------------

/// `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
///
/// OTP reference: `erts/preloaded/src/prim_file.erl:393` + `pwrite_list/3`.
/// Failure shape: `{error, {SuccessCount, Reason}}` where `SuccessCount` is
/// the number of pairs that succeeded before the failure.
pub(crate) fn pwrite2(fd_term: &Term, loc_bytes_term: &Term) -> Result<NativeOutcome, Exception> {
    // A bad [{Offset, IOData}] shape is the VALUE {error, badarg}, not a raise
    // -- OTP's prim_file:pwrite/2 catches badarg (see badarg_value).
    let Some(pairs) = parse_loc_bytes(loc_bytes_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let Some(file) = clone_file(handle)? else {
        return Ok(NativeOutcome::Return(closed_pwrite2_einval_term()));
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || blocking_pwrite_list(&file, &pairs))
            .await
            .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Parse `[{Offset, IOData}]`, flattening IOData eagerly.
///
/// Returns `None` on any shape error; the caller turns that into the VALUE
/// `{error, badarg}` rather than raising (OTP's `catch error:badarg` guard).
fn parse_loc_bytes(term: &Term) -> Option<Vec<(u64, Vec<u8>)>> {
    let mut pairs = Vec::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let ReprView::Tuple(elems) = cell_h.view() else {
                    return None;
                };
                if elems.len() != 2 {
                    return None;
                }
                let offset = crate::unsigned_offset_arg(&elems[0])?;
                let data = flatten_iolist(&elems[1])?;
                pairs.push((offset, data));
                cur = cell_t;
            }
            _ => return None,
        }
    }
    Some(pairs)
}

/// Execute the pwrite list: each pair in order; first error aborts with
/// `{error, {SuccessCount, Reason}}`. OTP `pwrite_list/3` (`prim_file.erl:412`).
fn blocking_pwrite_list(file: &File, pairs: &[(u64, Vec<u8>)]) -> Term {
    use rustix::io::pwrite;
    use std::os::unix::io::AsFd;

    for (successes, (base_offset, data)) in pairs.iter().enumerate() {
        let mut written = 0usize;
        let mut offset = *base_offset;
        let result = loop {
            if written >= data.len() {
                break Ok(());
            }
            match pwrite(file.as_fd(), &data[written..], offset) {
                Ok(0) => {
                    break Err(Atom::from_utf8(b"enospc").expect("posix atom"));
                }
                Ok(n) => {
                    written += n;
                    offset += n as u64;
                }
                Err(e) => break Err(errno_to_atom(e)),
            }
        };
        if let Err(reason) = result {
            // `{error, {SuccessCount, Reason}}` -- OTP `pwrite_list/3:412`.
            let count_term = Term::from(successes as i64);
            let inner = Term::tuple(vec![count_term, Term::atom(reason)]);
            let atom_error = Atom::from_utf8(b"error").expect("static atom");
            return Term::tuple(vec![Term::atom(atom_error), inner]);
        }
    }
    atom_ok()
}

// ---------------------------------------------------------------------------
// prim_file:ipread_s32bu_p32bu/3
// ---------------------------------------------------------------------------

/// `prim_file:ipread_s32bu_p32bu(Fd, Offset, MaxSize) ->
///     {ok, {Size, Pointer, Data}} | eof | {error, Reason}`.
///
/// Indexed positioned read: reads an 8-byte index block at `Offset` that
/// encodes `{Size :: u32be, Pointer :: u32be}`, then reads `Size` bytes at
/// `Pointer`.  Returns:
/// - `{ok, {Size, Pointer, <<Size:32, ...>>}}` on success.
/// - `eof` when the index block is too short (< 8 bytes), or when
///   `Size > MaxSize`, or when the payload read returns 0 bytes.
/// - `{error, Reason}` on I/O error.
///
/// This is the NIF `ipread_s32bu_p32bu_nif` from
/// `erts/emulator/nifs/common/prim_file_nif.c:914`.  OTP's
/// `prim_file.erl:ipread_s32bu_p32bu/3` calls `get_fd_data` to extract the
/// raw NIF resource and passes it to the NIF.  DREAM intercepts at the
/// `prim_file:ipread_s32bu_p32bu/3` level (accepting the full fd term) so the
/// `get_fd_data` extraction in `prim_file.erl` never runs.
///
/// The `MaxSize` argument is `(1 bsl 31) - 1` when the caller passes
/// `infinity`; `prim_file.erl` does this substitution before calling the NIF.
/// DREAM's BIF intercept fires before `prim_file.erl` runs, so we must handle
/// the `infinity` atom ourselves.
///
/// Used by `dets_utils:ipread/3` on every slot lookup / member / foldl / traverse.
pub(crate) fn ipread_s32bu_p32bu3(
    fd_term: &Term,
    offset_term: &Term,
    max_size_term: &Term,
) -> Result<NativeOutcome, Exception> {
    let pointer_offset: u64 =
        crate::unsigned_offset_arg(offset_term).ok_or_else(Exception::badarg_no_interner)?;
    // `infinity` is substituted by prim_file.erl before calling the NIF, but
    // DREAM intercepts before prim_file.erl runs, so handle it here.
    let max_payload_size: u64 = match max_size_term.view() {
        ReprView::Int(n) if n >= 0 => n as u64,
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => (1u64 << 31) - 1,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let handle = crate::handles::extract_handle(fd_term)?;
    let Some(file) = clone_file(handle)? else {
        return Ok(NativeOutcome::Return(closed_einval_term()));
    };

    trap_io(async move {
        tokio::task::spawn_blocking(move || {
            blocking_ipread_s32bu_p32bu(&file, pointer_offset, max_payload_size)
        })
        .await
        .unwrap_or_else(|_| error_term(atom_closed()))
    })
}

/// Execute the ipread: read the 8-byte index block, then the payload.
///
/// Index block layout (OTP `prim_file_nif.c:935`):
///   bytes[0..4] -> payload_size  (big-endian u32)
///   bytes[4..8] -> payload_offset (big-endian u32)
///
/// Returns `{ok, {Size, Pointer, Data}}` | `eof` | `{error, Reason}`.
fn blocking_ipread_s32bu_p32bu(file: &File, pointer_offset: u64, max_payload_size: u64) -> Term {
    use rustix::io::{Errno, pread};
    use std::os::unix::io::AsFd;

    // Step 1: read the 8-byte index block.
    let mut index_block = [0u8; 8];
    let mut bytes_read = 0usize;
    while bytes_read < 8 {
        match pread(
            file.as_fd(),
            &mut index_block[bytes_read..],
            pointer_offset + bytes_read as u64,
        ) {
            Ok(0) => break,
            Ok(n) => bytes_read += n,
            Err(Errno::INTR) => continue,
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }
    if bytes_read < 8 {
        // Short read: at or near EOF of the index block.  OTP returns `eof`.
        return atom_eof();
    }

    let payload_size = u32::from_be_bytes(index_block[0..4].try_into().expect("4 bytes")) as u64;
    let payload_offset = u32::from_be_bytes(index_block[4..8].try_into().expect("4 bytes")) as u64;

    if payload_size > max_payload_size {
        return atom_eof();
    }

    // Step 2: read `payload_size` bytes at `payload_offset`.
    if payload_size == 0 {
        // Zero-size payload (empty slot: <<0:32, 0:32>>).
        // OTP NIF: `enif_alloc_binary(0, ...)` then `efile_preadv` returns 0 bytes,
        // so it returns `{ok, {0, payload_offset, eof}}`.
        // `dets_utils:ipread` maps `{ok, {0, 0, eof}}` -> `[]` (empty slot).
        return ok_ipread_tuple_eof(payload_size, payload_offset);
    }

    let mut payload = vec![0u8; payload_size as usize];
    let mut written = 0usize;
    while written < payload.len() {
        match pread(
            file.as_fd(),
            &mut payload[written..],
            payload_offset + written as u64,
        ) {
            Ok(0) => break, // eof mid-payload
            Ok(n) => written += n,
            Err(Errno::INTR) => continue,
            Err(e) => return error_term(errno_to_atom(e)),
        }
    }

    if written == 0 {
        // Payload offset is at or past EOF: return `{ok, {Size, Offset, eof}}`.
        return ok_ipread_tuple_eof(payload_size, payload_offset);
    }

    payload.truncate(written);
    ok_ipread_tuple(payload_size, payload_offset, payload)
}

/// Build `{ok, {Size, Pointer, Data}}`.
fn ok_ipread_tuple(size: u64, pointer: u64, data: Vec<u8>) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        Term::tuple(vec![
            Term::from(size as i64),
            Term::from(pointer as i64),
            Term::binary(data),
        ]),
    ])
}

/// Build `{ok, {Size, Pointer, eof}}` (zero-byte payload read at valid offset).
fn ok_ipread_tuple_eof(size: u64, pointer: u64) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        Term::tuple(vec![
            Term::from(size as i64),
            Term::from(pointer as i64),
            atom_eof(),
        ]),
    ])
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Clone the underlying `File` out of a `PrimFileHandle`.
///
/// Returns `Ok(None)` when the handle is already closed. OTP's prim_file NIF
/// `file_handle_wrapper` returns `{error, einval}` for a CLOSED descriptor, and
/// the `pread/{2,3}` wrappers pass the tuple through unchanged
/// (`erts/preloaded/src/prim_file.erl:336-368`,
/// `erts/emulator/nifs/common/prim_file_nif.c:339-354`); the caller emits the
/// right shape (`{error, einval}` for pread, `{error, {0, einval}}` for the
/// pwrite/2 list form). `Err(badarg)` is reserved for a malformed fd term.
fn clone_file(handle: &crate::handles::PrimFileHandle) -> Result<Option<File>, Exception> {
    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in clone_file");
    match &*guard {
        None => Ok(None), // handle is closed
        Some(f) => f
            .try_clone()
            .map(Some)
            .map_err(|_| Exception::badarg_no_interner()),
    }
}

/// Spawn an async task and return `NativeOutcome::Trap`, or drive synchronously
/// when running outside the scheduler (unit tests). Mirrors `trap_io` in
/// `read_pos.rs`.
fn trap_io(
    fut: impl std::future::Future<Output = Term> + Send + 'static,
) -> Result<NativeOutcome, Exception> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };

    if async_bif::owning_pid_attribution().is_some() {
        let join_handle = handle.spawn(fut);
        let trap: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>,
        > = Box::pin(async move {
            match join_handle.await {
                Ok(result) => Ok(result),
                Err(_) => Ok(error_term(atom_closed())),
            }
        });
        Ok(NativeOutcome::Trap(trap))
    } else {
        Ok(NativeOutcome::Return(handle.block_on(fut)))
    }
}

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("static atom"))
}

fn atom_eof() -> Term {
    Term::atom(Atom::from_utf8(b"eof").expect("static atom"))
}

fn atom_closed() -> Atom {
    Atom::from_utf8(b"closed").expect("static atom")
}

/// `{error, einval}` -- the closed-descriptor shape for the single-result
/// pread/pwrite forms (see `clone_file`).
fn closed_einval_term() -> Term {
    error_term(Atom::from_utf8(b"einval").expect("static atom"))
}

/// `{error, {0, einval}}` -- the closed-descriptor shape for `pwrite/2`.
///
/// OTP `pwrite_list/3` wraps the NIF's `{error, einval}` as
/// `{error, {SuccessCount, einval}}`; on a closed handle the first pair fails,
/// so `SuccessCount` is 0 (`erts/preloaded/src/prim_file.erl:393-418`).
fn closed_pwrite2_einval_term() -> Term {
    let inner = Term::tuple(vec![
        Term::from(0i64),
        Term::atom(Atom::from_utf8(b"einval").expect("static atom")),
    ]);
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"error").expect("static atom")),
        inner,
    ])
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

/// The `{error, badarg}` VALUE returned by `prim_file:pread/pwrite` on a
/// malformed argument (bad offset, non-integer size, bad `[{Off, _}]` shape).
///
/// OTP's `prim_file:pread/2,3` and `pwrite/2,3` wrap their body in
/// `try ... catch error:badarg -> {error, badarg}` (`prim_file.erl`): the
/// badarg is a RETURNED value, never a raise. Raising would crash the calling
/// `file_io_server` gen_server and the handle would go `terminated`.
fn badarg_value() -> Term {
    error_term(Atom::from_utf8(b"badarg").expect("static atom"))
}

fn ok_binary(bytes: Vec<u8>) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"ok").expect("static atom")),
        Term::binary(bytes),
    ])
}

fn proper_list(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for it in items.into_iter().rev() {
        acc = Term::cons(it, acc);
    }
    acc
}

/// Map a `rustix::io::Errno` to a posix `Atom`.
///
/// Covers the errno values that `pread(2)` and `pwrite(2)` can plausibly
/// return. Unknown codes fall through to `eio`.
fn errno_to_atom(e: rustix::io::Errno) -> Atom {
    use rustix::io::Errno;
    let s = match e {
        Errno::ACCESS => "eacces",
        Errno::AGAIN => "eagain",
        Errno::BADF => "ebadf",
        Errno::FBIG => "efbig",
        Errno::INVAL => "einval",
        Errno::IO => "eio",
        Errno::ISDIR => "eisdir",
        Errno::NOSPC => "enospc",
        Errno::NOSYS => "enosys",
        Errno::NXIO => "enxio",
        Errno::OVERFLOW => "eoverflow",
        Errno::PERM => "eperm",
        Errno::PIPE => "epipe",
        Errno::ROFS => "erofs",
        Errno::SPIPE => "espipe",
        _ => "eio",
    };
    Atom::from_utf8(s.as_bytes()).expect("posix atom")
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use dreamvm_term::{ErasedResource, ReprView};
    use tempfile::NamedTempFile;

    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"))
    }

    fn unwrap_bif(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("unexpected Except in off-slot test: {exc:?}"),
            NativeOutcome::Trap(_) => panic!("unexpected Trap in off-slot test"),
            NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
        }
    }

    fn open_temp_fd() -> (Term, NamedTempFile) {
        let tmp = NamedTempFile::new().expect("tempfile");
        // [read, write, binary] -- OTP: `read_write` is not a valid mode list atom.
        let modes = Term::cons(
            Term::atom(Atom::from_utf8(b"read").expect("atom")),
            Term::cons(
                Term::atom(Atom::from_utf8(b"write").expect("atom")),
                Term::cons(
                    Term::atom(Atom::from_utf8(b"binary").expect("atom")),
                    Term::nil(),
                ),
            ),
        );
        let fd_result =
            crate::handles::open(tmp.path(), &modes).expect("handles::open should not raise");
        let fd_term = if let ReprView::Tuple(elems) = fd_result.view() {
            elems[1].clone()
        } else {
            panic!("expected outer ok-tuple from open");
        };
        (fd_term, tmp)
    }

    fn term_tag(t: &Term) -> String {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            ReprView::Tuple(elems) => {
                if let ReprView::Atom(a) = elems[0].view() {
                    a.atom().as_str().to_owned()
                } else {
                    "<unknown>".to_owned()
                }
            }
            _ => "<unknown>".to_owned(),
        }
    }

    #[test]
    fn pread3_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"abcdefgh").expect("write content");

        // pread at offset 3, size 4 -> should return "defg".
        let offset = Term::from(3i64);
        let size = Term::from(4i64);
        let result = unwrap_bif(pread3(&fd, &offset, &size).expect("pread3 ok"));
        let (tag, data_bytes) = if let ReprView::Tuple(elems) = result.view() {
            let tag = term_tag(&elems[0]);
            let bytes = if let ReprView::Binary(b) = elems[1].view() {
                b.to_vec()
            } else {
                panic!("expected binary payload");
            };
            (tag, bytes)
        } else {
            panic!("expected tuple from pread3");
        };
        assert_eq!(tag, "ok");
        assert_eq!(data_bytes.as_slice(), b"defg");
    }

    #[test]
    fn pread3_eof_returns_eof_atom() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"hello").expect("write");

        // pread at offset 10 (past EOF) -> eof.
        let offset = Term::from(10i64);
        let size = Term::from(5i64);
        let result = unwrap_bif(pread3(&fd, &offset, &size).expect("pread3 ok"));
        assert_eq!(term_tag(&result), "eof");
    }

    #[test]
    fn pread2_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"abcdefgh").expect("write");

        // Read [{0,3}, {5,2}] -> {ok, [<<"abc">>, <<"fg">>]}
        let loc_nums = Term::cons(
            Term::tuple(vec![Term::from(0i64), Term::from(3i64)]),
            Term::cons(
                Term::tuple(vec![Term::from(5i64), Term::from(2i64)]),
                Term::nil(),
            ),
        );
        let result = unwrap_bif(pread2(&fd, &loc_nums).expect("pread2 ok"));
        let (tag, list_is_cons) = if let ReprView::Tuple(elems) = result.view() {
            (
                term_tag(&elems[0]),
                matches!(elems[1].view(), ReprView::Cons(_, _)),
            )
        } else {
            panic!("expected outer ok-tuple from pread2");
        };
        assert_eq!(tag, "ok");
        assert!(list_is_cons, "expected non-empty list result");
    }

    #[test]
    fn pwrite3_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"hello world").expect("write");

        // pwrite at offset 6 -> "WORLD"
        let offset = Term::from(6i64);
        let data = Term::binary(b"WORLD".to_vec());
        let result = unwrap_bif(pwrite3(&fd, &offset, &data).expect("pwrite3 ok"));
        assert_eq!(term_tag(&result), "ok");

        let contents = std::fs::read(tmp.path()).expect("read file");
        assert_eq!(&contents, b"hello WORLD");
    }

    #[test]
    fn pwrite3_negative_offset_is_einval_value_not_raise() {
        // A negative integer offset is NOT badarg: it casts to a large u64 and
        // the pwrite(2) syscall returns EINVAL -> {error, einval} as a VALUE
        // (probed OTP 29.0.1: prim_file:pwrite(Fd, -1, <<"x">>) -> {error,
        // einval}). It must NOT raise -- raising would crash the file_io_server.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let offset = Term::from(-1i64);
        let data = Term::binary(b"x".to_vec());
        let result = unwrap_bif(pwrite3(&fd, &offset, &data).expect("must return a value"));
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(term_tag(&elems[0]), "error", "{result:?}");
            assert_eq!(term_tag(&elems[1]), "einval", "{result:?}");
        } else {
            panic!("expected {{error, einval}} value, got {result:?}");
        }
    }

    #[test]
    fn pwrite3_non_integer_offset_is_badarg_value_not_raise() {
        // A non-integer offset IS badarg, but as a VALUE {error, badarg}, not a
        // raise -- OTP's prim_file:pwrite/3 catches badarg. Raising crashes the
        // calling file_io_server (handle -> terminated).
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let offset = Term::atom(Atom::from_utf8(b"not_int").expect("atom"));
        let data = Term::binary(b"x".to_vec());
        let result = unwrap_bif(pwrite3(&fd, &offset, &data).expect("must return a value"));
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(term_tag(&elems[0]), "error", "{result:?}");
            assert_eq!(term_tag(&elems[1]), "badarg", "{result:?}");
        } else {
            panic!("expected {{error, badarg}} value, got {result:?}");
        }
    }

    #[test]
    fn pread3_non_integer_size_is_badarg_value_not_raise() {
        // A non-integer Size is the VALUE {error, badarg}, never a raise.
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        let offset = Term::from(0i64);
        let size = Term::atom(Atom::from_utf8(b"not_int").expect("atom"));
        let result = unwrap_bif(pread3(&fd, &offset, &size).expect("must return a value"));
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(term_tag(&elems[0]), "error", "{result:?}");
            assert_eq!(term_tag(&elems[1]), "badarg", "{result:?}");
        } else {
            panic!("expected {{error, badarg}} value, got {result:?}");
        }
    }

    #[test]
    fn ipread_s32bu_p32bu_slot_with_data() {
        // Write a synthetic DETS-style slot + bucket to a temp file and verify
        // that ipread_s32bu_p32bu reads the bucket correctly.
        //
        // Slot (8 bytes at offset 0):  <<21:32, 8:32>>  (BinsSize=21, NewPos=8)
        // Bucket (21 bytes at offset 8):
        //   <<21:32, 0x12345678:32, 0:32, ...>>  (ACTIVE marker + padding)
        let _guard = rt().enter();
        let tmp = tempfile::NamedTempFile::new().expect("tempfile");

        // Build synthetic slot + bucket bytes.
        // Slot: payload_size=21 at payload_offset=8.
        // Bucket: 21 bytes starting with <<21:32, 0x12345678:32, ...>>.
        let payload: Vec<u8> = {
            let mut v = Vec::new();
            v.extend_from_slice(&21u32.to_be_bytes()); // BinSize = 21 (4 bytes)
            v.extend_from_slice(&0x12345678u32.to_be_bytes()); // ?ACTIVE (4 bytes)
            v.extend_from_slice(&0u32.to_be_bytes()); // size field (4 bytes)
            v.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04, 0x05]); // 9 bytes of object data
            assert_eq!(v.len(), 21, "payload must be exactly 21 bytes");
            v
        };

        // Slot entry: <<payload_size:32, payload_offset:32>> = <<21:32, 8:32>>.
        let slot: Vec<u8> = {
            let mut v = Vec::with_capacity(8);
            v.extend_from_slice(&21u32.to_be_bytes()); // payload_size
            v.extend_from_slice(&8u32.to_be_bytes()); // payload_offset (right after slot)
            v
        };

        // Write slot then payload.
        let mut file_bytes = slot;
        file_bytes.extend_from_slice(&payload);
        std::fs::write(tmp.path(), &file_bytes).expect("write test file");

        let (fd, _tmp2) = open_temp_fd();
        // Re-open the temp file we just wrote.
        let fd_term = {
            let modes = Term::cons(
                Term::atom(Atom::from_utf8(b"read").expect("atom")),
                Term::cons(
                    Term::atom(Atom::from_utf8(b"binary").expect("atom")),
                    Term::nil(),
                ),
            );
            let res = crate::handles::open(tmp.path(), &modes).expect("open ok");
            if let ReprView::Tuple(elems) = res.view() {
                elems[1].clone()
            } else {
                panic!("bad open result")
            }
        };
        let _ = fd; // suppress warning

        // ipread at offset 0, max_size infinity atom.
        let offset_term = Term::from(0i64);
        let max_term = Term::atom(Atom::from_utf8(b"infinity").expect("atom"));
        let result =
            unwrap_bif(ipread_s32bu_p32bu3(&fd_term, &offset_term, &max_term).expect("ipread ok"));

        // Expected: {ok, {21, 8, <<...21 bytes...>>}}.
        let ReprView::Tuple(outer) = result.view() else {
            panic!("expected outer tuple")
        };
        assert_eq!(outer.len(), 2);
        assert_eq!(term_tag(&outer[0]), "ok");
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("expected inner tuple")
        };
        assert_eq!(inner.len(), 3);
        // size = 21
        assert!(matches!(inner[0].view(), ReprView::Int(21)));
        // pointer = 8
        assert!(matches!(inner[1].view(), ReprView::Int(8)));
        // data = 21 bytes
        let ReprView::Binary(data) = inner[2].view() else {
            panic!("expected binary data")
        };
        assert_eq!(data.len(), 21);
        assert_eq!(&data[0..4], &21u32.to_be_bytes());
        assert_eq!(&data[4..8], &0x12345678u32.to_be_bytes());
    }

    #[test]
    fn ipread_s32bu_p32bu_empty_slot_returns_eof_tuple() {
        // Slot with <<0:32, 0:32>> -> should return {ok, {0, 0, eof}}.
        let _guard = rt().enter();
        let tmp = tempfile::NamedTempFile::new().expect("tempfile");
        std::fs::write(tmp.path(), [0u8; 8]).expect("write empty slot");

        let modes = Term::cons(
            Term::atom(Atom::from_utf8(b"read").expect("atom")),
            Term::nil(),
        );
        let res = crate::handles::open(tmp.path(), &modes).expect("open ok");
        let fd_term = if let ReprView::Tuple(elems) = res.view() {
            elems[1].clone()
        } else {
            panic!("bad open result")
        };

        let offset_term = Term::from(0i64);
        let max_term = Term::from(2147483647i64); // (1 bsl 31) - 1
        let result =
            unwrap_bif(ipread_s32bu_p32bu3(&fd_term, &offset_term, &max_term).expect("ipread ok"));

        // Empty slot: payload_size=0, payload_offset=0, payload read returns 0 bytes.
        // Rust implementation: returns {ok, {0, 0, eof}} (size==0 forces eof path).
        let ReprView::Tuple(outer) = result.view() else {
            panic!("expected outer tuple")
        };
        assert_eq!(outer.len(), 2);
        assert_eq!(term_tag(&outer[0]), "ok");
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("expected inner tuple")
        };
        assert_eq!(inner.len(), 3);
        assert!(matches!(inner[0].view(), ReprView::Int(0)));
        assert!(matches!(inner[1].view(), ReprView::Int(0)));
        assert_eq!(term_tag(&inner[2]), "eof");
    }

    #[test]
    fn pwrite2_happy_path() {
        let _guard = rt().enter();
        let (fd, tmp) = open_temp_fd();
        std::fs::write(tmp.path(), b"         ").expect("write spaces");

        let loc_bytes = Term::cons(
            Term::tuple(vec![Term::from(0i64), Term::binary(b"foo".to_vec())]),
            Term::cons(
                Term::tuple(vec![Term::from(6i64), Term::binary(b"bar".to_vec())]),
                Term::nil(),
            ),
        );
        let result = unwrap_bif(pwrite2(&fd, &loc_bytes).expect("pwrite2 ok"));
        assert_eq!(term_tag(&result), "ok");

        let contents = std::fs::read(tmp.path()).expect("read");
        assert_eq!(&contents[0..3], b"foo");
        assert_eq!(&contents[6..9], b"bar");
    }

    /// A closed handle yields `{error, einval}` for the single-result forms.
    ///
    /// OTP's prim_file NIF `file_handle_wrapper` returns `{error, einval}` for a
    /// CLOSED descriptor and `pread/3` passes it through unchanged
    /// (`erts/preloaded/src/prim_file.erl:336-342`,
    /// `erts/emulator/nifs/common/prim_file_nif.c:339-354`).
    #[test]
    fn pread3_closed_fd_returns_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let result =
            unwrap_bif(pread3(&fd, &Term::from(0i64), &Term::from(4i64)).expect("no raise"));
        assert_eq!(result, closed_einval_term());
    }

    /// `pwrite/3` on a closed handle yields `{error, einval}`.
    #[test]
    fn pwrite3_closed_fd_returns_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let data = Term::binary(b"x".to_vec());
        let result = unwrap_bif(pwrite3(&fd, &Term::from(0i64), &data).expect("no raise"));
        assert_eq!(result, closed_einval_term());
    }

    /// `pwrite/2` on a closed handle yields `{error, {0, einval}}`.
    ///
    /// OTP's `pwrite_list/3` wraps the NIF's `{error, einval}` as
    /// `{error, {SuccessCount, einval}}`; on a closed handle the first pair
    /// fails so `SuccessCount` is 0 (`erts/preloaded/src/prim_file.erl:393-418`).
    #[test]
    fn pwrite2_closed_fd_returns_zero_einval() {
        let _guard = rt().enter();
        let (fd, _tmp) = open_temp_fd();
        crate::handles::extract_handle(&fd)
            .expect("extract handle")
            .force_close();
        let loc_bytes = Term::cons(
            Term::tuple(vec![Term::from(0i64), Term::binary(b"x".to_vec())]),
            Term::nil(),
        );
        let result = unwrap_bif(pwrite2(&fd, &loc_bytes).expect("no raise"));
        assert_eq!(result, closed_pwrite2_einval_term());
    }
}
