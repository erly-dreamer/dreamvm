//! POSIX descriptor duplication for socket:open(FD, Options).
//!
//! An Erlang integer carries no Rust borrow lifetime. `std` and `socket2`
//! require an already valid borrowed descriptor, so they cannot validate this
//! input. The kernel validates the ordinal before we acquire ownership of the
//! fresh duplicate. This is necessary FFI, not an algorithm optimization.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::AsRawFd;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// Owns the kernel event queue, never the watched caller descriptor.
pub(super) struct Readiness(OwnedFd);

impl AsRawFd for Readiness {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

impl Readiness {
    pub(super) fn new(descriptor: Nonowning, write: bool) -> io::Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: epoll_create1 has no pointer argument and returns a fresh
            // owned queue descriptor. Only that descriptor becomes OwnedFd.
            let queue = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
            if queue < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: queue is newly allocated and has no other Rust owner.
            let queue = unsafe { OwnedFd::from_raw_fd(queue) };
            let mut event = libc::epoll_event {
                events: (if write { libc::EPOLLOUT } else { libc::EPOLLIN }) as u32,
                u64: 0,
            };
            // SAFETY: event is initialized and readable for the syscall.
            // epoll_ctl validates the caller ordinal without taking ownership.
            checked(unsafe {
                libc::epoll_ctl(
                    queue.as_raw_fd(),
                    libc::EPOLL_CTL_ADD,
                    descriptor.0,
                    &mut event,
                )
            })?;
            Ok(Self(queue))
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            // SAFETY: kqueue takes no pointers and returns a fresh queue fd.
            let queue = unsafe { libc::kqueue() };
            if queue < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the successful kqueue allocated this unique descriptor.
            let queue = unsafe { OwnedFd::from_raw_fd(queue) };
            // SAFETY: all-zero kevent fields represent integer zero/null; the
            // fields used by EV_ADD are initialized below.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            event.ident = descriptor.0 as _;
            event.filter = if write {
                libc::EVFILT_WRITE
            } else {
                libc::EVFILT_READ
            };
            event.flags = libc::EV_ADD | libc::EV_ENABLE;
            // SAFETY: event is initialized; no output buffer is supplied.
            checked(unsafe {
                libc::kevent(
                    queue.as_raw_fd(),
                    &event,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            })?;
            Ok(Self(queue))
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )))]
        {
            let _ = (descriptor, write);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// Consume an event without waiting. AsyncFd watches only the owned queue.
    pub(super) fn ready(&self) -> io::Result<bool> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let mut event = libc::epoll_event { events: 0, u64: 0 };
            // SAFETY: event is a writable single-element output buffer;
            // timeout zero never blocks a runtime thread.
            let count = unsafe { libc::epoll_wait(self.as_raw_fd(), &mut event, 1, 0) };
            if count < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(count != 0)
            }
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            // SAFETY: kevent's integer/pointer fields admit zero initialization.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            let timeout = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: one writable event, no changelist, and initialized timeout.
            let count = unsafe {
                libc::kevent(
                    self.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut event,
                    1,
                    &timeout,
                )
            };
            if count < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(count != 0)
            }
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )))]
        {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

/// Read and write readiness for a classic FDOPEN wrapper. Only the event
/// queues are owned; retiring the wrapper never closes or shuts down the
/// externally owned socket ordinal.
pub(crate) struct ClassicExternalSocket {
    descriptor: Nonowning,
    read: tokio::io::unix::AsyncFd<Readiness>,
    write: tokio::io::unix::AsyncFd<Readiness>,
}

impl ClassicExternalSocket {
    pub(crate) fn new(fd: RawFd) -> io::Result<std::sync::Arc<Self>> {
        let descriptor = Nonowning(fd);
        let read = tokio::io::unix::AsyncFd::new(Readiness::new(descriptor, false)?)?;
        let write = tokio::io::unix::AsyncFd::new(Readiness::new(descriptor, true)?)?;
        let socket = std::sync::Arc::new(Self {
            descriptor,
            read,
            write,
        });
        descriptor.nonblocking()?;
        #[cfg(target_vendor = "apple")]
        descriptor.write_integer_option(libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)?;
        Ok(socket)
    }

    pub(crate) fn descriptor(&self) -> Nonowning {
        self.descriptor
    }

    pub(crate) async fn async_io<T>(
        &self,
        interest: tokio::io::Interest,
        mut operation: impl FnMut() -> io::Result<T>,
    ) -> io::Result<T> {
        let queue = if interest.is_writable() {
            &self.write
        } else {
            &self.read
        };
        loop {
            match operation() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            let mut ready = queue.readable().await?;
            if !queue.get_ref().ready()? {
                ready.clear_ready();
            }
        }
    }

    pub(crate) fn poll_read(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &mut [u8],
    ) -> std::task::Poll<io::Result<usize>> {
        if bytes.is_empty() {
            return std::task::Poll::Ready(Ok(0));
        }
        loop {
            match nix::sys::socket::recv(
                self.descriptor.0,
                bytes,
                nix::sys::socket::MsgFlags::empty(),
            ) {
                Ok(length) => return std::task::Poll::Ready(Ok(length)),
                Err(nix::errno::Errno::EINTR) => continue,
                Err(nix::errno::Errno::EAGAIN) => {}
                Err(error) => {
                    return std::task::Poll::Ready(Err(io::Error::from_raw_os_error(error as i32)));
                }
            }
            let mut ready = std::task::ready!(self.read.poll_read_ready(cx))?;
            if !self.read.get_ref().ready()? {
                ready.clear_ready();
            }
        }
    }

    pub(crate) fn poll_write(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        // Unlike the process-wide signal disposition, a per-send flag also
        // protects embedded hosts. Apple uses SO_NOSIGPIPE at construction.
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "haiku",
            target_os = "fuchsia"
        ))]
        let flags = nix::sys::socket::MsgFlags::MSG_NOSIGNAL;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "haiku",
            target_os = "fuchsia"
        )))]
        let flags = nix::sys::socket::MsgFlags::empty();
        loop {
            match nix::sys::socket::send(self.descriptor.0, bytes, flags) {
                Ok(length) => return std::task::Poll::Ready(Ok(length)),
                Err(nix::errno::Errno::EINTR) => continue,
                Err(nix::errno::Errno::EAGAIN) => {}
                Err(error) => {
                    return std::task::Poll::Ready(Err(io::Error::from_raw_os_error(error as i32)));
                }
            }
            let mut ready = std::task::ready!(self.write.poll_read_ready(cx))?;
            if !self.write.get_ref().ready()? {
                ready.clear_ready();
            }
        }
    }
}

impl AsRawFd for ClassicExternalSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.descriptor.0
    }
}

/// An ordinal supplied by Erlang. This is neither a Rust borrow nor an owner;
/// every operation asks the kernel to validate it again.
#[derive(Clone, Copy)]
pub(super) struct Nonowning(pub(super) RawFd);

impl Nonowning {
    pub(super) fn read_integer_option(self, level: i32, option: i32) -> io::Result<i32> {
        let mut bytes = [0; std::mem::size_of::<libc::c_int>()];
        let used =
            crate::raw_sockopt::raw_getsockopt_into_ordinal(self.0, level, option, &mut bytes)?;
        if used != bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(i32::from_ne_bytes(bytes))
    }

    pub(super) fn write_integer_option(
        self,
        level: i32,
        option: i32,
        value: i32,
    ) -> io::Result<()> {
        crate::raw_sockopt::raw_setsockopt_ordinal(self.0, level, option, &value.to_ne_bytes())
    }

    pub(super) fn writev(self, slices: &[io::IoSlice<'_>]) -> io::Result<usize> {
        let count = libc::c_int::try_from(slices.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: IoSlice is ABI compatible with iovec on Unix. All slices
        // remain readable throughout the call. The kernel validates the fd.
        let count = unsafe { libc::writev(self.0, slices.as_ptr().cast(), count) };
        if count < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(count as usize)
        }
    }
    pub(super) fn accept(self) -> io::Result<OwnedFd> {
        // The accepted descriptor is close-on-exec so spawned port children
        // never inherit a live socket, as OTP's accept4(SOCK_CLOEXEC) ensures.
        // SAFETY: null address arguments request no peer address output. The
        // kernel validates the listener and returns a fresh accepted descriptor.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let descriptor = unsafe {
            libc::accept4(
                self.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            )
        };
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let descriptor =
            unsafe { libc::accept(self.0, std::ptr::null_mut(), std::ptr::null_mut()) };
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: accept returned a newly allocated, uniquely owned fd.
        let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            // SAFETY: fcntl takes integer arguments and touches no Rust memory.
            checked(unsafe {
                libc::fcntl(descriptor.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC)
            })?;
            Nonowning(descriptor.as_raw_fd()).nonblocking()?;
        }
        Ok(descriptor)
    }
    pub(super) fn nonblocking(self) -> io::Result<()> {
        // SAFETY: fcntl validates an integer ordinal and touches no Rust memory.
        let flags = unsafe { libc::fcntl(self.0, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the flags argument is an integer, not a pointer.
        checked(unsafe { libc::fcntl(self.0, libc::F_SETFL, flags | libc::O_NONBLOCK) })
    }

    pub(super) fn address(self, peer: bool) -> io::Result<socket2::SockAddr> {
        // SAFETY: socket2 supplies initialized, suitably aligned sockaddr
        // storage and its writable length. The kernel validates the ordinal
        // and writes no more than that length; no fd lifetime is fabricated.
        unsafe {
            socket2::SockAddr::try_init(|storage, length| {
                let result = if peer {
                    libc::getpeername(self.0, storage.cast(), length)
                } else {
                    libc::getsockname(self.0, storage.cast(), length)
                };
                checked(result)
            })
            .map(|(_, address)| address)
        }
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
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn duplicate(fd: RawFd) -> io::Result<OwnedFd> {
    // The duplicate is close-on-exec so spawned port children never inherit it.
    // SAFETY: fcntl takes integers, not pointers. Invalid ordinals return an
    // errno; success creates a new descriptor owned exclusively by this call.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful dup returned a fresh descriptor. No other Rust
    // owner exists, and OwnedFd closes it exactly once on every exit path.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

pub(super) fn integer_option(fd: RawFd, option: i32) -> io::Result<i32> {
    Nonowning(fd).read_integer_option(libc::SOL_SOCKET, option)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    fn close_on_exec(fd: RawFd) -> bool {
        // SAFETY: F_GETFD takes no pointer argument.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0);
        flags & libc::FD_CLOEXEC != 0
    }

    #[test]
    fn duplicated_descriptor_is_close_on_exec() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let duplicate = duplicate(listener.as_raw_fd()).unwrap();
        assert!(close_on_exec(duplicate.as_raw_fd()));
    }

    #[test]
    fn accepted_descriptor_is_close_on_exec() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let accepted = Nonowning(listener.as_raw_fd()).accept().unwrap();
        assert!(close_on_exec(accepted.as_raw_fd()));
    }
}
