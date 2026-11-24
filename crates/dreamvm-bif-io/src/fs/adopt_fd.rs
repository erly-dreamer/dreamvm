//! Adopting a descriptor number for `prim_file:file_desc_to_ref_nif/1`.
//!
//! OTP's `efile_from_fd` (`erts/emulator/nifs/unix/unix_prim_file.c`) makes a
//! file handle that owns the descriptor its caller names by number, the way
//! `application_controller` reads `-configfd`. Neither `std` nor `rustix` nor
//! `erly-file` can turn a number into a descriptor without `unsafe`:
//! `BorrowedFd::borrow_raw` and `OwnedFd::from_raw_fd` are the only
//! constructors. This module is the crate's one necessary-FFI exception
//! (ADR 0021).
#![allow(unsafe_code)]

use std::fs::File;
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd};

use rustix::io::Errno;

/// Takes ownership of descriptor `fd` as an open file, as `efile_from_fd`
/// does: `EBADF` when the process has no such descriptor, which is what
/// `fcntl(F_GETFL)` tests. Any other `fcntl` failure still adopts it.
///
/// # Errors
/// `Errno::BADF` for a negative or closed descriptor.
pub(crate) fn adopt_descriptor(fd: i32) -> Result<File, Errno> {
    if fd < 0 {
        return Err(Errno::BADF);
    }
    // SAFETY: `fd` is not -1, and the borrow lasts only for one
    // `fcntl(F_GETFL)`, which reads no memory; the kernel validates the number.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    if rustix::fs::fcntl_getfl(borrowed) == Err(Errno::BADF) {
        return Err(Errno::BADF);
    }
    // SAFETY: `fcntl` above validated that `fd` is open in this process, and
    // ownership transfers exactly once: this `OwnedFd` becomes the file
    // handle's descriptor, which closes it once on `close/1` or owner exit, as
    // OTP's `efile_close` does. Every later use goes through the kernel, which
    // validates the number, so a caller naming a descriptor something else also
    // owns cannot cause memory unsafety.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}
