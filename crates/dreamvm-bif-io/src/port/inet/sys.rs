//! The socket calls whose Linux form some other Unix hosts lack.

use std::os::fd::OwnedFd;

use rustix::net::{AddressFamily, Protocol, SendFlags, SocketType};

/// A write to a closed connection fails without a `SIGPIPE`. Apple hosts have
/// no such flag; Rust programs ignore the signal there.
#[cfg(not(target_vendor = "apple"))]
pub(super) const SEND_FLAGS: SendFlags = SendFlags::NOSIGNAL;
#[cfg(target_vendor = "apple")]
pub(super) const SEND_FLAGS: SendFlags = SendFlags::empty();

/// A nonblocking, close-on-exec socket.
pub(super) fn socket(
    family: AddressFamily,
    kind: SocketType,
    protocol: Option<Protocol>,
) -> rustix::io::Result<OwnedFd> {
    #[cfg(not(target_vendor = "apple"))]
    return rustix::net::socket_with(family, kind, nonblock_cloexec(), protocol);
    #[cfg(target_vendor = "apple")]
    set_nonblock_cloexec(rustix::net::socket(family, kind, protocol)?)
}

/// Takes a waiting connection, as a nonblocking, close-on-exec socket.
pub(super) fn accept(listener: &OwnedFd) -> rustix::io::Result<OwnedFd> {
    #[cfg(not(target_vendor = "apple"))]
    return rustix::net::accept_with(listener, nonblock_cloexec());
    #[cfg(target_vendor = "apple")]
    set_nonblock_cloexec(rustix::net::accept(listener)?)
}

#[cfg(not(target_vendor = "apple"))]
fn nonblock_cloexec() -> rustix::net::SocketFlags {
    rustix::net::SocketFlags::NONBLOCK | rustix::net::SocketFlags::CLOEXEC
}

#[cfg(target_vendor = "apple")]
fn set_nonblock_cloexec(fd: OwnedFd) -> rustix::io::Result<OwnedFd> {
    rustix::io::ioctl_fioclex(&fd)?;
    rustix::io::ioctl_fionbio(&fd, true)?;
    Ok(fd)
}

/// Sends up to `count` bytes of `file` from `offset`; `0` at its end.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn sendfile(
    socket: &OwnedFd,
    file: &OwnedFd,
    mut offset: u64,
    count: usize,
) -> rustix::io::Result<usize> {
    rustix::fs::sendfile(socket, file, Some(&mut offset), count)
}

/// Sends up to `count` bytes of `file` from `offset`, through a buffer; `0` at
/// its end. What the socket does not take is read again.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn sendfile(
    socket: &OwnedFd,
    file: &OwnedFd,
    offset: u64,
    count: usize,
) -> rustix::io::Result<usize> {
    let mut buf = vec![0u8; count.min(64 * 1024)];
    match rustix::io::pread(file, &mut buf, offset)? {
        0 => Ok(0),
        n => rustix::net::send(socket, &buf[..n], SEND_FLAGS),
    }
}
