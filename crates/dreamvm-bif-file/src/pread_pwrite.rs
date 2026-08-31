//! `prim_file:pread/{2,3}` and `prim_file:pwrite/{2,3}`.
//!
//! ## OTP contracts
//!
//! ### pread/3
//! `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
//! Reads up to `Size` bytes at the absolute byte offset `Offset`, without
//! advancing the file's seek position. Returns `eof` when `Offset` is at or
//! beyond EOF. OTP reference: `prim_file:pread/3` (`pread_nif/3`).
//!
//! ### pread/2
//! `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
//! Multi-position read: `LocNums` is `[{Offset, Size}]`. Each pair is read
//! independently; individual `eof` results become the atom `eof` in the result
//! list; the first I/O error aborts the whole call. OTP reference:
//! `prim_file:pread/2` (`pread_list/3`).
//!
//! ### pwrite/3
//! `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
//! Writes `IOData` at absolute byte offset `Offset` without moving the seek
//! position. OTP reference: `prim_file:pwrite/3` (`pwrite_nif/3`).
//!
//! ### pwrite/2
//! `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
//! Multi-position write: `LocBytes` is `[{Offset, IOData}]`. Writes each pair
//! in order; on failure returns `{error, {SuccessCount, Reason}}`. OTP
//! reference: `prim_file:pwrite/2` (`pwrite_list/3`).
//!
//! ## Async dispatch
//!
//! Positioned reads and writes can block on slow/remote storage. All four
//! variants use `NativeOutcome::Trap(future)` per the established pattern from
//! `sendfile.rs` / `copy.rs`.

use std::fs::File;
use std::sync::Arc;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use num_traits::ToPrimitive as _;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::iolist::flatten_iolist;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedPosition {
    Value(u64),
    Badarg,
    Einval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedListTerminal {
    Badarg,
    FunctionClause,
}

pub(crate) enum SelectedPositionedRequest {
    PreadOne {
        handle: Arc<crate::handles::PrimFileHandle>,
        offset: SelectedPosition,
        size: SelectedPosition,
    },
    PreadMany {
        handle: Arc<crate::handles::PrimFileHandle>,
        pairs: Vec<(SelectedPosition, SelectedPosition)>,
        terminal: Option<SelectedListTerminal>,
    },
    PwriteOne {
        handle: Arc<crate::handles::PrimFileHandle>,
        offset: SelectedPosition,
        data: Vec<u8>,
    },
    PwriteMany {
        handle: Arc<crate::handles::PrimFileHandle>,
        pairs: Vec<(SelectedPosition, Vec<u8>)>,
        terminal: Option<SelectedListTerminal>,
    },
}

pub(crate) enum SelectedPositionedTerminal {
    Reply(crate::trap::FileReply),
    FunctionClause,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn positioned_number(term: &Term) -> SelectedPosition {
    match term.view() {
        ReprView::Int(value) => u64::try_from(value)
            .map(SelectedPosition::Value)
            .unwrap_or(SelectedPosition::Einval),
        ReprView::BigInt(value) => value
            .to_u64()
            .map(SelectedPosition::Value)
            .unwrap_or(SelectedPosition::Einval),
        ReprView::Float(_) => SelectedPosition::Einval,
        _ => SelectedPosition::Badarg,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn dispatch_positioned(request: SelectedPositionedRequest) -> Result<NativeOutcome, Exception> {
    crate::trap::trap_io_cancellable_try_build(
        move |token| run_selected_positioned(request, token),
        |terminal| match terminal {
            SelectedPositionedTerminal::Reply(reply) => Ok(reply.into_term()),
            SelectedPositionedTerminal::FunctionClause => {
                Err(Exception::function_clause_no_interner())
            }
        },
    )
}

fn selected_position(value: SelectedPosition) -> Result<u64, Atom> {
    match value {
        SelectedPosition::Value(value) => Ok(value),
        SelectedPosition::Badarg => Err(Atom::known("badarg")),
        SelectedPosition::Einval => Err(Atom::known("einval")),
    }
}

fn selected_pread_once(
    file: &File,
    offset: SelectedPosition,
    size: SelectedPosition,
    token: &dreamvm_resources::CancelToken,
) -> Result<PreadItem, Atom> {
    let offset = selected_position(offset)?;
    let size = selected_position(size)?;
    let size = usize::try_from(size).map_err(|_| Atom::known("einval"))?;
    blocking_pread_once_cancellable(file, offset, size, token)
}

fn selected_pwrite_once(
    file: &File,
    offset: SelectedPosition,
    data: &[u8],
    token: &dreamvm_resources::CancelToken,
) -> Result<(), Atom> {
    let offset = selected_position(offset)?;
    blocking_pwrite_loop_cancellable(file, offset, data, token)
}

/// Run one selected positioned-I/O plan after bounded lexical projection.
///
/// The worker locks the original handle rather than cloning the descriptor.
/// This preserves owner-down/close ordering: a close admitted before this
/// worker observes `None`, while a close racing after admission is completed
/// by `PendingCloseGuard` when the operation releases the exact source.
pub(crate) fn run_selected_positioned(
    request: SelectedPositionedRequest,
    token: dreamvm_resources::CancelToken,
) -> SelectedPositionedTerminal {
    use crate::trap::FileReply;

    let (handle, empty, leading_terminal) = match &request {
        SelectedPositionedRequest::PreadOne { handle, .. }
        | SelectedPositionedRequest::PwriteOne { handle, .. } => (Arc::clone(handle), None, None),
        SelectedPositionedRequest::PreadMany {
            handle,
            pairs,
            terminal,
        } => (
            Arc::clone(handle),
            pairs
                .is_empty()
                .then(|| FileReply::ok_value(FileReply::list([]))),
            pairs.is_empty().then_some(*terminal).flatten(),
        ),
        SelectedPositionedRequest::PwriteMany {
            handle,
            pairs,
            terminal,
        } => (
            Arc::clone(handle),
            pairs.is_empty().then(FileReply::ok),
            pairs.is_empty().then_some(*terminal).flatten(),
        ),
    };

    if let Some(terminal) = leading_terminal {
        return match terminal {
            SelectedListTerminal::Badarg => {
                SelectedPositionedTerminal::Reply(FileReply::error(Atom::known("badarg")))
            }
            SelectedListTerminal::FunctionClause => SelectedPositionedTerminal::FunctionClause,
        };
    }
    if let Some(reply) = empty {
        return SelectedPositionedTerminal::Reply(reply);
    }

    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in positioned worker");
    let Some(file) = guard.as_ref() else {
        let reply = match request {
            SelectedPositionedRequest::PwriteMany { .. } => FileReply::tuple([
                FileReply::atom("error"),
                FileReply::tuple([FileReply::integer(0), FileReply::atom("einval")]),
            ]),
            _ => FileReply::error(Atom::known("einval")),
        };
        return SelectedPositionedTerminal::Reply(reply);
    };

    let terminal = match request {
        SelectedPositionedRequest::PreadOne { offset, size, .. } => {
            match selected_pread_once(file, offset, size, &token) {
                Ok(PreadItem::Eof) => FileReply::atom("eof"),
                Ok(PreadItem::Bin(bytes)) => FileReply::ok_value(FileReply::binary(bytes)),
                Err(reason) => FileReply::error(reason),
            }
        }
        SelectedPositionedRequest::PreadMany {
            pairs, terminal, ..
        } => {
            let mut items = Vec::with_capacity(pairs.len());
            for (offset, size) in pairs {
                match selected_pread_once(file, offset, size, &token) {
                    Ok(PreadItem::Eof) => items.push(FileReply::atom("eof")),
                    Ok(PreadItem::Bin(bytes)) => items.push(FileReply::binary(bytes)),
                    Err(reason) => {
                        return SelectedPositionedTerminal::Reply(FileReply::error(reason));
                    }
                }
            }
            if let Some(terminal) = terminal {
                return match terminal {
                    SelectedListTerminal::Badarg => {
                        SelectedPositionedTerminal::Reply(FileReply::error(Atom::known("badarg")))
                    }
                    SelectedListTerminal::FunctionClause => {
                        SelectedPositionedTerminal::FunctionClause
                    }
                };
            }
            FileReply::ok_value(FileReply::list(items))
        }
        SelectedPositionedRequest::PwriteOne { offset, data, .. } => {
            match selected_pwrite_once(file, offset, &data, &token) {
                Ok(()) => FileReply::ok(),
                Err(reason) => FileReply::error(reason),
            }
        }
        SelectedPositionedRequest::PwriteMany {
            pairs, terminal, ..
        } => {
            let mut successes = 0usize;
            for (offset, data) in pairs {
                match selected_pwrite_once(file, offset, &data, &token) {
                    Ok(()) => successes += 1,
                    Err(reason) => {
                        return SelectedPositionedTerminal::Reply(FileReply::tuple([
                            FileReply::atom("error"),
                            FileReply::tuple([
                                FileReply::integer(successes),
                                FileReply::Atom(reason),
                            ]),
                        ]));
                    }
                }
            }
            if let Some(terminal) = terminal {
                return match terminal {
                    SelectedListTerminal::Badarg => {
                        SelectedPositionedTerminal::Reply(FileReply::error(Atom::known("badarg")))
                    }
                    SelectedListTerminal::FunctionClause => {
                        SelectedPositionedTerminal::FunctionClause
                    }
                };
            }
            FileReply::ok()
        }
    };
    SelectedPositionedTerminal::Reply(terminal)
}

// ---------------------------------------------------------------------------
// prim_file:pread/3
// ---------------------------------------------------------------------------

/// `prim_file:pread(Fd, Offset, Size) -> eof | {ok, Binary} | {error, Reason}`.
///
/// OTP reference: `prim_file:pread/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn pread3(
    fd_term: &Term,
    offset_term: &Term,
    size_term: &Term,
) -> Result<NativeOutcome, Exception> {
    let handle = crate::handles::extract_handle_owned(fd_term)?;
    dispatch_positioned(SelectedPositionedRequest::PreadOne {
        handle,
        offset: positioned_number(offset_term),
        size: positioned_number(size_term),
    })
}

/// Single positioned read: `pread(2)` at `offset`, up to `size` bytes.
///
/// Returns `eof` when zero bytes are read (at or past EOF),
/// `{ok, Binary}` for a partial or full read, `{error, Reason}` on I/O error.
/// Retries on `EINTR`.
fn blocking_pread_once_cancellable(
    file: &File,
    offset: u64,
    size: usize,
    token: &dreamvm_resources::CancelToken,
) -> Result<PreadItem, Atom> {
    use rustix::io::{Errno, pread};
    use std::os::unix::io::AsFd;

    if size == 0 {
        return Ok(PreadItem::Eof);
    }

    let mut buf = vec![0u8; size];
    loop {
        if token.is_cancelled() {
            return Err(Atom::known("closed"));
        }
        match pread(file.as_fd(), &mut buf[..], offset) {
            Ok(0) => return Ok(PreadItem::Eof),
            Ok(n) => {
                buf.truncate(n);
                return Ok(PreadItem::Bin(buf));
            }
            Err(Errno::INTR) => continue,
            Err(error) => return Err(errno_to_atom(error)),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:pread/2
// ---------------------------------------------------------------------------

/// `prim_file:pread(Fd, LocNums) -> {ok, [eof | Binary]} | {error, Reason}`.
///
/// Each `{Offset, Size}` pair is read independently; individual EOF becomes
/// the atom `eof` in the result list; the first I/O error aborts the call.
/// OTP reference: `prim_file:pread/2` (`pread_list/3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn pread2(fd_term: &Term, loc_nums_term: &Term) -> Result<NativeOutcome, Exception> {
    let handle = crate::handles::extract_handle_owned(fd_term)?;
    let (pairs, terminal) = parse_pread_plan(loc_nums_term);
    dispatch_positioned(SelectedPositionedRequest::PreadMany {
        handle,
        pairs,
        terminal,
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_pread_plan(
    term: &Term,
) -> (
    Vec<(SelectedPosition, SelectedPosition)>,
    Option<SelectedListTerminal>,
) {
    let mut pairs = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return (pairs, None),
            ReprView::Cons(head, tail) => {
                let ReprView::Tuple(fields) = head.view() else {
                    return (pairs, Some(SelectedListTerminal::FunctionClause));
                };
                if fields.len() != 2 {
                    return (pairs, Some(SelectedListTerminal::FunctionClause));
                }
                pairs.push((positioned_number(&fields[0]), positioned_number(&fields[1])));
                cursor = tail;
            }
            _ => return (pairs, Some(SelectedListTerminal::FunctionClause)),
        }
    }
}

/// One positioned-read result for `pread/2`: `eof` or the bytes read.
enum PreadItem {
    Eof,
    Bin(Vec<u8>),
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/3
// ---------------------------------------------------------------------------

/// `prim_file:pwrite(Fd, Offset, IOData) -> ok | {error, Reason}`.
///
/// OTP reference: `prim_file:pwrite/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn pwrite3(
    fd_term: &Term,
    offset_term: &Term,
    data_term: &Term,
) -> Result<NativeOutcome, Exception> {
    let Some(data) = flatten_iolist(data_term) else {
        return Ok(NativeOutcome::Return(badarg_value()));
    };
    let handle = crate::handles::extract_handle_owned(fd_term)?;
    dispatch_positioned(SelectedPositionedRequest::PwriteOne {
        handle,
        offset: positioned_number(offset_term),
        data,
    })
}

/// Blocking pwrite loop: retries short writes until all bytes are written.
///
/// OTP's `pwrite_nif` issues a single `pwrite(2)` and returns
/// `{continue, BytesWritten, Remainder}` on short writes; `pwrite_plain` loops.
/// DREAM consolidates the loop here so the blocking task captures the whole
/// operation in one spawn.
fn blocking_pwrite_loop_cancellable(
    file: &File,
    mut offset: u64,
    data: &[u8],
    token: &dreamvm_resources::CancelToken,
) -> Result<(), Atom> {
    use rustix::io::pwrite;
    use std::os::unix::io::AsFd;

    let mut written = 0usize;
    while written < data.len() {
        if token.is_cancelled() {
            return Err(Atom::known("closed"));
        }
        match pwrite(file.as_fd(), &data[written..], offset) {
            Ok(0) => {
                // Zero-byte pwrite on a non-empty slice should not happen on
                // regular files; treat as ENOSPC to match OTP's error path.
                return Err(Atom::from_utf8(b"enospc").expect("posix atom"));
            }
            Ok(n) => {
                written += n;
                offset += n as u64;
            }
            Err(error) => return Err(errno_to_atom(error)),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/2
// ---------------------------------------------------------------------------

/// `prim_file:pwrite(Fd, LocBytes) -> ok | {error, {N, Reason}}`.
///
/// Failure shape: `{error, {SuccessCount, Reason}}` where `SuccessCount` is
/// the number of pairs that succeeded before the failure. OTP reference:
/// `prim_file:pwrite/2` (`pwrite_list/3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn pwrite2(fd_term: &Term, loc_bytes_term: &Term) -> Result<NativeOutcome, Exception> {
    let handle = crate::handles::extract_handle_owned(fd_term)?;
    let (pairs, terminal) = parse_pwrite_plan(loc_bytes_term);
    dispatch_positioned(SelectedPositionedRequest::PwriteMany {
        handle,
        pairs,
        terminal,
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_pwrite_plan(
    term: &Term,
) -> (
    Vec<(SelectedPosition, Vec<u8>)>,
    Option<SelectedListTerminal>,
) {
    let mut pairs = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return (pairs, None),
            ReprView::Cons(head, tail) => {
                let ReprView::Tuple(fields) = head.view() else {
                    return (pairs, Some(SelectedListTerminal::FunctionClause));
                };
                if fields.len() != 2 {
                    return (pairs, Some(SelectedListTerminal::FunctionClause));
                }
                let Some(data) = flatten_iolist(&fields[1]) else {
                    return (pairs, Some(SelectedListTerminal::Badarg));
                };
                pairs.push((positioned_number(&fields[0]), data));
                cursor = tail;
            }
            _ => return (pairs, Some(SelectedListTerminal::FunctionClause)),
        }
    }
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
/// This is OTP's `ipread_s32bu_p32bu_nif`. OTP's
/// `prim_file:ipread_s32bu_p32bu/3` calls `get_fd_data` to extract the
/// raw NIF resource and passes it to the NIF.  DREAM intercepts at the
/// `prim_file:ipread_s32bu_p32bu/3` level (accepting the full fd term) so the
/// `get_fd_data` extraction never runs.
///
/// The `MaxSize` argument is `(1 bsl 31) - 1` when the caller passes
/// `infinity`; `prim_file:ipread_s32bu_p32bu/3` does this substitution before
/// calling the NIF. DREAM's BIF intercept fires before that Erlang body runs,
/// so we must handle the `infinity` atom ourselves.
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| blocking_ipread_s32bu_p32bu(&file, pointer_offset, max_payload_size),
            build_ipread_term,
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        crate::trap::trap_io_cancellable_build(
            move |_token| blocking_ipread_s32bu_p32bu(&file, pointer_offset, max_payload_size),
            build_selected_ipread,
        )
    }
}

enum IpReadResult {
    Eof,
    Data {
        size: u64,
        pointer: u64,
        data: Option<Vec<u8>>,
    },
    Error(Atom),
}

/// Execute the ipread: read the 8-byte index block, then the payload.
///
/// Index block layout (OTP `ipread_s32bu_p32bu_nif`):
///   bytes[0..4] -> payload_size  (big-endian u32)
///   bytes[4..8] -> payload_offset (big-endian u32)
///
/// Returns `{ok, {Size, Pointer, Data}}` | `eof` | `{error, Reason}`.
fn blocking_ipread_s32bu_p32bu(
    file: &File,
    pointer_offset: u64,
    max_payload_size: u64,
) -> IpReadResult {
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
            Err(error) => return IpReadResult::Error(errno_to_atom(error)),
        }
    }
    if bytes_read < 8 {
        // Short read: at or near EOF of the index block.  OTP returns `eof`.
        return IpReadResult::Eof;
    }

    let payload_size = u32::from_be_bytes(index_block[0..4].try_into().expect("4 bytes")) as u64;
    let payload_offset = u32::from_be_bytes(index_block[4..8].try_into().expect("4 bytes")) as u64;

    if payload_size > max_payload_size {
        return IpReadResult::Eof;
    }

    // Step 2: read `payload_size` bytes at `payload_offset`.
    if payload_size == 0 {
        // Zero-size payload (empty slot: <<0:32, 0:32>>).
        // OTP NIF: `enif_alloc_binary(0, ...)` then `efile_preadv` returns 0 bytes,
        // so it returns `{ok, {0, payload_offset, eof}}`.
        // `dets_utils:ipread` maps `{ok, {0, 0, eof}}` -> `[]` (empty slot).
        return IpReadResult::Data {
            size: payload_size,
            pointer: payload_offset,
            data: None,
        };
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
            Err(error) => return IpReadResult::Error(errno_to_atom(error)),
        }
    }

    if written == 0 {
        // Payload offset is at or past EOF: return `{ok, {Size, Offset, eof}}`.
        return IpReadResult::Data {
            size: payload_size,
            pointer: payload_offset,
            data: None,
        };
    }

    payload.truncate(written);
    IpReadResult::Data {
        size: payload_size,
        pointer: payload_offset,
        data: Some(payload),
    }
}

fn build_ipread_term(result: IpReadResult) -> Term {
    match result {
        IpReadResult::Eof => atom_eof(),
        IpReadResult::Data {
            size,
            pointer,
            data: Some(data),
        } => ok_ipread_tuple(size, pointer, data),
        IpReadResult::Data {
            size,
            pointer,
            data: None,
        } => ok_ipread_tuple_eof(size, pointer),
        IpReadResult::Error(reason) => error_term(reason),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_selected_ipread(result: IpReadResult) -> crate::trap::FileReply {
    match result {
        IpReadResult::Eof => crate::trap::FileReply::atom("eof"),
        IpReadResult::Data {
            size,
            pointer,
            data,
        } => {
            let data = data.map_or_else(
                || crate::trap::FileReply::atom("eof"),
                crate::trap::FileReply::binary,
            );
            let detail = crate::trap::FileReply::tuple([
                crate::trap::FileReply::integer(size),
                crate::trap::FileReply::integer(pointer),
                data,
            ]);
            crate::trap::FileReply::ok_value(detail)
        }
        IpReadResult::Error(reason) => crate::trap::FileReply::error(reason),
    }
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
/// the `pread/{2,3}` wrappers pass the tuple through unchanged; the caller
/// emits the right shape (`{error, einval}` for pread, `{error, {0, einval}}`
/// for the pwrite/2 list form). `Err(badarg)` is reserved for a malformed fd
/// term.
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

// ---------------------------------------------------------------------------
// Term constructors
// ---------------------------------------------------------------------------

fn atom_eof() -> Term {
    Term::atom(Atom::from_utf8(b"eof").expect("static atom"))
}

/// `{error, einval}`: the closed-descriptor shape for the single-result
/// pread/pwrite forms (see `clone_file`).
fn closed_einval_term() -> Term {
    error_term(Atom::from_utf8(b"einval").expect("static atom"))
}

fn error_term(reason: Atom) -> Term {
    let atom_error = Atom::from_utf8(b"error").expect("static atom");
    Term::tuple(vec![Term::atom(atom_error), Term::atom(reason)])
}

/// The `{error, badarg}` VALUE returned by `prim_file:pread/pwrite` on a
/// malformed argument (bad offset, non-integer size, bad `[{Off, _}]` shape).
///
/// OTP's `prim_file:pread/2,3` and `pwrite/2,3` wrap their body in
/// `try ... catch error:badarg -> {error, badarg}`: the badarg is a RETURNED
/// value, never a raise. Raising would crash the calling `file_io_server`
/// gen_server and the handle would go `terminated`.
fn badarg_value() -> Term {
    error_term(Atom::from_utf8(b"badarg").expect("static atom"))
}

use crate::errno::errno_to_atom;

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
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
            NativeOutcome::Yielding(_) => panic!("unexpected Yielding in off-slot test"),
            NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
            NativeOutcome::AwaitMailbox(_) => panic!("unexpected AwaitMailbox"),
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
        // (probed OTP 29.0.5: prim_file:pwrite(Fd, -1, <<"x">>) -> {error,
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
        let expected = crate::trap::FileReply::tuple([
            crate::trap::FileReply::atom("error"),
            crate::trap::FileReply::tuple([
                crate::trap::FileReply::integer(0),
                crate::trap::FileReply::atom("einval"),
            ]),
        ])
        .into_term();
        assert_eq!(result, expected);
    }
}
