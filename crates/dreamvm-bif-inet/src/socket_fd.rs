//! Adopting a caller-supplied descriptor for `socket:open/1,2`.
//!
//! `prim_socket:open(FD, Opts)` hands the host an integer, and there is no safe
//! way to turn an `i32` into an owned or borrowed descriptor: `OwnedFd` and
//! `BorrowedFd` both make the caller assert the number really is an open
//! descriptor this process may use. `dup(2)` is the narrowest place to make
//! that assertion, and once it succeeds every later operation is safe Rust on
//! an `OwnedFd`.
//!
//! The `#[allow(unsafe_code)]` attribute below covers only this module. The
//! crate's other necessary-FFI seams are isolated independently in
//! `raw_sockopt.rs`, `getifaddrs.rs`, `net_nif.rs`, `socket_ioctl.rs`, and
//! `sctp_sys.rs`; all remaining modules are safe Rust.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// Duplicate a caller-supplied descriptor into one DREAM owns.
///
/// OTP's `essio_open_with_fd` does the same `dup(2)`, and for the same reason:
/// the duplicate shares the original's open file description (so options,
/// bindings, and connection state are the caller's) while giving the runtime a
/// descriptor whose lifetime it controls. `EBADF` for a number that is not an
/// open descriptor is the host's answer and is reported as such.
///
/// # Safety contract (isolated here)
///
/// `libc::dup` validates `fd` itself and returns `-1`/`EBADF` for anything that
/// is not an open descriptor in this process, so the only unchecked step is
/// wrapping a *successful* `dup` result in `OwnedFd`. That descriptor is fresh,
/// owned by no one else, and never handed out as a raw number, so the
/// `FromRawFd` obligation -- sole ownership of a valid open descriptor -- holds
/// by construction.
pub fn dup_descriptor(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY (the `dup` call): passing an arbitrary integer to `dup(2)` is
    // defined; the kernel returns `EBADF` when it does not name an open
    // descriptor.
    let duplicate = unsafe { libc::dup(fd) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `duplicate` is a fresh descriptor this call just created and
    // nothing else holds; `OwnedFd` becomes its sole owner.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}
