//! POSIX descriptor duplication for socket:open(FD, Options).
//!
//! An Erlang integer carries no Rust borrow lifetime. `std` and `socket2`
//! require an already valid borrowed descriptor, so they cannot validate this
//! input. The kernel validates the ordinal before we acquire ownership of the
//! fresh duplicate. This is necessary FFI, not an algorithm optimization.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

pub(super) fn duplicate(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: dup takes an integer, not a pointer. Invalid ordinals return an
    // errno; success creates a new descriptor owned exclusively by this call.
    let duplicate = unsafe { libc::dup(fd) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful dup returned a fresh descriptor. No other Rust
    // owner exists, and OwnedFd closes it exactly once on every exit path.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}
