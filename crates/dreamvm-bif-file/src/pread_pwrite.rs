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
//! variants run typed requests on the dirty-I/O worker and return semantic
//! replies for construction on the resumed caller heap.

use std::fs::File;

use erly_symbols::Atom;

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
        handle: crate::handles::SelectedFileDescriptor,
        offset: SelectedPosition,
        size: SelectedPosition,
    },
    PreadMany {
        handle: crate::handles::SelectedFileDescriptor,
        pairs: Vec<(SelectedPosition, SelectedPosition)>,
        terminal: Option<SelectedListTerminal>,
    },
    PwriteOne {
        handle: crate::handles::SelectedFileDescriptor,
        offset: SelectedPosition,
        data: Vec<u8>,
    },
    PwriteMany {
        handle: crate::handles::SelectedFileDescriptor,
        pairs: Vec<(SelectedPosition, Vec<u8>)>,
        terminal: Option<SelectedListTerminal>,
    },
}

pub(crate) enum SelectedPositionedTerminal {
    Reply(crate::trap::FileReply),
    FunctionClause,
}

fn selected_position(value: SelectedPosition) -> Result<u64, Atom> {
    match value {
        SelectedPosition::Value(value) => Ok(value),
        SelectedPosition::Badarg => Err(Atom::known("badarg")),
        SelectedPosition::Einval => Err(Atom::known("einval")),
    }
}

fn selected_pread_once(
    file: &crate::handles::PrimFileBacking,
    offset: SelectedPosition,
    size: SelectedPosition,
    token: &dreamvm_resources::CancelToken,
) -> Result<PreadItem, Atom> {
    let offset = selected_position(offset)?;
    let size = selected_position(size)?;
    // prim_file_nif.c reads Size with enif_get_int64.
    if i64::try_from(size).is_err() {
        return Err(Atom::known("einval"));
    }
    let size = usize::try_from(size).map_err(|_| Atom::known("einval"))?;
    match file {
        crate::handles::PrimFileBacking::Host(file) => {
            blocking_pread_once_cancellable(file, offset, size, token)
        }
        crate::handles::PrimFileBacking::Immutable(_) => {
            if token.is_cancelled() {
                return Err(Atom::known("closed"));
            }
            let mut bytes = zeroed_buffer(size)?;
            let count = file.read_at(&mut bytes, offset).map_err(|error| {
                crate::errno::errno_to_atom(
                    rustix::io::Errno::from_io_error(&error).unwrap_or(rustix::io::Errno::IO),
                )
            })?;
            bytes.truncate(count);
            if count == 0 {
                Ok(PreadItem::Eof)
            } else {
                Ok(PreadItem::Bin(bytes))
            }
        }
    }
}

/// A zero-filled read buffer, or `enomem` where `enif_alloc_binary` fails.
fn zeroed_buffer(size: usize) -> Result<Vec<u8>, Atom> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Atom::known("enomem"))?;
    bytes.resize(size, 0);
    Ok(bytes)
}

fn selected_pwrite_once(
    file: &crate::handles::PrimFileBacking,
    offset: SelectedPosition,
    data: &[u8],
    token: &dreamvm_resources::CancelToken,
) -> Result<(), Atom> {
    let offset = selected_position(offset)?;
    match file {
        crate::handles::PrimFileBacking::Host(file) => {
            blocking_pwrite_loop_cancellable(file, offset, data, token)
        }
        crate::handles::PrimFileBacking::Immutable(_) if data.is_empty() => Ok(()),
        crate::handles::PrimFileBacking::Immutable(_) => Err(Atom::known("ebadf")),
    }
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
        | SelectedPositionedRequest::PwriteOne { handle, .. } => (handle.clone(), None, None),
        SelectedPositionedRequest::PreadMany {
            handle,
            pairs,
            terminal,
        } => (
            handle.clone(),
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
            handle.clone(),
            pairs.is_empty().then(FileReply::ok),
            pairs.is_empty().then_some(*terminal).flatten(),
        ),
    };

    let guard = handle
        .file_ref()
        .lock()
        .expect("PrimFileHandle mutex poisoned in positioned worker");
    if token.is_cancelled() {
        return SelectedPositionedTerminal::Reply(FileReply::error(Atom::known("closed")));
    }
    if matches!(
        request,
        SelectedPositionedRequest::PwriteOne { .. } | SelectedPositionedRequest::PwriteMany { .. }
    ) && let Err(error) = handle.wipe_positioned_read_buffer()
    {
        return SelectedPositionedTerminal::Reply(error.reply());
    }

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
                                FileReply::unsigned_integer(successes as u64),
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

    let mut buf = zeroed_buffer(size)?;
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

/// One positioned-read result for `pread/2`: `eof` or the bytes read.
enum PreadItem {
    Eof,
    Bin(Vec<u8>),
}

// ---------------------------------------------------------------------------
// prim_file:pwrite/3
// ---------------------------------------------------------------------------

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

use crate::errno::errno_to_atom;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handles::PrimFileBacking;

    fn pread(size: u64) -> Result<PreadItem, Atom> {
        let file = PrimFileBacking::Host(File::open("/dev/null").expect("open /dev/null"));
        let token = dreamvm_resources::CancelToken::new();
        selected_pread_once(
            &file,
            SelectedPosition::Value(0),
            SelectedPosition::Value(size),
            &token,
        )
    }

    #[test]
    fn unallocatable_size_is_enomem_not_an_abort() {
        assert_eq!(pread(1 << 40).err(), Some(Atom::known("enomem")));
        assert_eq!(pread(1 << 62).err(), Some(Atom::known("enomem")));
    }

    #[test]
    fn size_beyond_int64_is_einval() {
        assert_eq!(pread(1 << 63).err(), Some(Atom::known("einval")));
        assert_eq!(pread(u64::MAX).err(), Some(Atom::known("einval")));
    }

    #[test]
    fn reading_nothing_from_a_host_file_is_eof() {
        assert!(matches!(pread(16), Ok(PreadItem::Eof)));
    }
}
