//! POSIX descriptor duplication for socket:open(FD, Options).
//!
//! An Erlang integer carries no Rust borrow lifetime. `std` and `socket2`
//! require an already valid borrowed descriptor, so they cannot validate this
//! input. The kernel validates the ordinal before we acquire ownership of the
//! fresh duplicate. This is necessary FFI, not an algorithm optimization.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// An ordinal supplied by Erlang. This is neither a Rust borrow nor an owner;
/// every operation asks the kernel to validate it again.
#[derive(Clone, Copy)]
pub(super) struct Nonowning(pub(super) RawFd);

impl Nonowning {
    pub(super) fn nonblocking(self) -> io::Result<()> {
        // SAFETY: fcntl validates an integer ordinal and touches no Rust memory.
        let flags = unsafe { libc::fcntl(self.0, libc::F_GETFL) };
        if flags < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: the flags argument is an integer, not a pointer.
        checked(unsafe { libc::fcntl(self.0, libc::F_SETFL, flags | libc::O_NONBLOCK) })
    }

    pub(super) fn address(self, peer: bool) -> io::Result<socket2::SockAddr> {
        // SAFETY: socket2 supplies initialized, suitably aligned sockaddr
        // storage and its writable length. The kernel validates the ordinal
        // and writes no more than that length; no fd lifetime is fabricated.
        unsafe { socket2::SockAddr::try_init(|storage, length| {
            let result = if peer {
                libc::getpeername(self.0, storage.cast(), length)
            } else {
                libc::getsockname(self.0, storage.cast(), length)
            };
            checked(result)
        }).map(|(_, address)| address) }
    }

    pub(super) fn bind(self, address: &socket2::SockAddr) -> io::Result<()> {
        // SAFETY: the address owns initialized storage of exactly len bytes.
        checked(unsafe { libc::bind(self.0, address.as_ptr(), address.len()) })
    }

    pub(super) fn connect(self, address: &socket2::SockAddr) -> io::Result<()> {
        // SAFETY: the address owns initialized storage of exactly len bytes.
        checked(unsafe { libc::connect(self.0, address.as_ptr(), address.len()) })
    }

    pub(super) fn listen(self, backlog: i32) -> io::Result<()> {
        // SAFETY: listen validates integer arguments and takes no pointer.
        checked(unsafe { libc::listen(self.0, backlog) })
    }

    pub(super) fn shutdown(self, how: std::net::Shutdown) -> io::Result<()> {
        let how = match how {
            std::net::Shutdown::Read => libc::SHUT_RD,
            std::net::Shutdown::Write => libc::SHUT_WR,
            std::net::Shutdown::Both => libc::SHUT_RDWR,
        };
        // SAFETY: shutdown validates integer arguments and takes no pointer.
        checked(unsafe { libc::shutdown(self.0, how) })
    }
}

fn checked(result: libc::c_int) -> io::Result<()> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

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

pub(super) fn integer_option(fd: RawFd, option: i32) -> io::Result<i32> {
    let mut value: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&value) as libc::socklen_t;
    // SAFETY: value and length are writable objects with the supplied sizes.
    // The kernel validates the ordinal; no descriptor borrow or ownership is
    // inferred from an Erlang integer.
    let result = unsafe {
        libc::getsockopt(fd, libc::SOL_SOCKET, option,
            (&mut value as *mut libc::c_int).cast(), &mut length)
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != std::mem::size_of_val(&value) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(value)
}
