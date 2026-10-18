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

/// The classic driver's current descriptor and its admitted readiness selections.
/// Halves lend this one source, so FDOPEN never replaces an accepted operation.
pub(crate) struct ClassicSocket {
    selection: std::sync::Mutex<SocketSelection>,
}

struct SocketSelection {
    descriptor: Nonowning,
    supplied_type: Option<(u8, u8)>,
    read: std::sync::Arc<SocketReadiness>,
    write: std::sync::Arc<SocketReadiness>,
    read_wait: Option<SocketWait>,
    write_wait: Option<SocketWait>,
    ignored: bool,
    // Deregister every borrowed readiness source before closing an owned fd.
    owner: Option<socket2::Socket>,
}

// Owned sockets can register their original ordinal directly. Prebound donors
// may already belong to another reactor registration, so only those sources
// need an independently owned event queue.
enum SocketReadiness {
    Unregistered,
    Direct(tokio::io::unix::AsyncFd<Nonowning>),
    Prebound(tokio::io::unix::AsyncFd<Readiness>),
}

impl SocketReadiness {
    fn poll_attempt<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        write: bool,
        operation: impl FnOnce() -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        use std::task::Poll;
        match self {
            Self::Unregistered => Poll::Ready(Err(io::ErrorKind::WouldBlock.into())),
            Self::Direct(queue) => {
                let ready = if write {
                    queue.poll_write_ready(cx)
                } else {
                    queue.poll_read_ready(cx)
                };
                let mut ready = std::task::ready!(ready)?;
                let result = operation();
                if result
                    .as_ref()
                    .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
                {
                    ready.clear_ready();
                }
                Poll::Ready(result)
            }
            Self::Prebound(queue) => loop {
                let mut ready = std::task::ready!(queue.poll_read_ready(cx))?;
                if !queue.get_ref().ready()? {
                    ready.clear_ready();
                    continue;
                }
                return Poll::Ready(operation());
            },
        }
    }

    async fn async_io<T>(
        &self,
        interest: tokio::io::Interest,
        mut operation: impl FnMut() -> io::Result<T>,
    ) -> io::Result<T> {
        match self {
            Self::Unregistered => Err(io::ErrorKind::WouldBlock.into()),
            Self::Direct(queue) => queue.async_io(interest, |_| operation()).await,
            Self::Prebound(queue) => loop {
                match operation() {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    result => return result,
                }
                let mut ready = queue.readable().await?;
                if !queue.get_ref().ready()? {
                    ready.clear_ready();
                }
            },
        }
    }
}

struct SocketWait {
    queue: std::sync::Arc<SocketReadiness>,
    first_attempt: Option<Nonowning>,
    waker: Option<std::task::Waker>,
}

/// Retires the exact passive selection before its original slot is released.
pub(crate) struct ClassicReadSelection(std::sync::Arc<ClassicSocket>);
impl Drop for ClassicReadSelection {
    fn drop(&mut self) {
        self.0
            .selection
            .lock()
            .expect("classic selection poisoned")
            .read_wait = None;
    }
}

impl ClassicSocket {
    pub(crate) fn new(fd: RawFd, supplied_type: (u8, u8)) -> io::Result<std::sync::Arc<Self>> {
        let socket = Self::with_owner(Nonowning(fd), None)?;
        socket
            .selection
            .lock()
            .expect("classic selection poisoned")
            .supplied_type = Some(supplied_type);
        Ok(socket)
    }

    pub(crate) fn owned(socket: socket2::Socket) -> io::Result<std::sync::Arc<Self>> {
        Self::try_owned(socket).map_err(|(_, error)| error)
    }

    // Driver promotion must restore its same socket on registration refusal.
    pub(crate) fn try_owned(
        socket: socket2::Socket,
    ) -> Result<std::sync::Arc<Self>, (socket2::Socket, io::Error)> {
        Self::try_owned_state(socket, true)
    }

    pub(crate) fn try_owned_open(
        socket: socket2::Socket,
    ) -> Result<std::sync::Arc<Self>, (socket2::Socket, io::Error)> {
        Self::try_owned_state(socket, false)
    }

    fn try_owned_state(
        socket: socket2::Socket,
        registered: bool,
    ) -> Result<std::sync::Arc<Self>, (socket2::Socket, io::Error)> {
        let descriptor = Nonowning(socket.as_raw_fd());
        let registration = (|| {
            descriptor.nonblocking()?;
            #[cfg(target_vendor = "apple")]
            descriptor.write_integer_option(libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)?;
            if registered {
                tokio::io::unix::AsyncFd::new(descriptor).map(SocketReadiness::Direct)
            } else {
                Ok(SocketReadiness::Unregistered)
            }
        })();
        let registration = match registration {
            Ok(registration) => std::sync::Arc::new(registration),
            Err(error) => return Err((socket, error)),
        };
        Ok(Self::from_selection(
            descriptor,
            Some(socket),
            registration.clone(),
            registration,
        ))
    }

    pub(crate) fn registered(
        socket: std::sync::Arc<tokio::io::unix::AsyncFd<socket2::Socket>>,
    ) -> io::Result<std::sync::Arc<Self>> {
        let socket = std::sync::Arc::try_unwrap(socket)
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        Self::owned(socket.into_inner())
    }

    fn queues(
        descriptor: Nonowning,
    ) -> io::Result<(
        std::sync::Arc<SocketReadiness>,
        std::sync::Arc<SocketReadiness>,
    )> {
        Ok((
            std::sync::Arc::new(SocketReadiness::Prebound(tokio::io::unix::AsyncFd::new(
                Readiness::new(descriptor, false)?,
            )?)),
            std::sync::Arc::new(SocketReadiness::Prebound(tokio::io::unix::AsyncFd::new(
                Readiness::new(descriptor, true)?,
            )?)),
        ))
    }

    fn with_owner(
        descriptor: Nonowning,
        owner: Option<socket2::Socket>,
    ) -> io::Result<std::sync::Arc<Self>> {
        let (read, write) = Self::queues(descriptor)?;
        descriptor.nonblocking()?;
        #[cfg(target_vendor = "apple")]
        descriptor.write_integer_option(libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)?;
        Ok(Self::from_selection(descriptor, owner, read, write))
    }

    fn from_selection(
        descriptor: Nonowning,
        owner: Option<socket2::Socket>,
        read: std::sync::Arc<SocketReadiness>,
        write: std::sync::Arc<SocketReadiness>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            selection: std::sync::Mutex::new(SocketSelection {
                descriptor,
                supplied_type: None,
                owner,
                read,
                write,
                read_wait: None,
                write_wait: None,
                ignored: false,
            }),
        })
    }

    pub(crate) fn descriptor(&self) -> Nonowning {
        self.selection
            .lock()
            .expect("classic selection poisoned")
            .descriptor
    }

    pub(crate) fn supplied_type(&self) -> Option<(u8, u8)> {
        self.selection
            .lock()
            .expect("classic selection poisoned")
            .supplied_type
    }

    pub(crate) fn prebound(&self) -> bool {
        self.selection
            .lock()
            .expect("classic selection poisoned")
            .owner
            .is_none()
    }

    pub(crate) fn begin_receive(self: &std::sync::Arc<Self>) -> ClassicReadSelection {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        state.read_wait = Some(SocketWait {
            queue: state.read.clone(),
            first_attempt: Some(state.descriptor),
            waker: None,
        });
        ClassicReadSelection(self.clone())
    }

    pub(crate) fn read_admission_pending(&self) -> bool {
        let state = self.selection.lock().expect("classic selection poisoned");
        !state.ignored
            && state
                .read_wait
                .as_ref()
                .is_some_and(|wait| wait.first_attempt.is_some())
    }

    /// Commit the validated FDOPEN callback without closing the overwritten fd.
    pub(crate) fn replace(&self, fd: RawFd, supplied_type: (u8, u8)) -> io::Result<()> {
        use std::os::fd::IntoRawFd;
        let descriptor = Nonowning(fd);
        let (read, write) = Self::queues(descriptor)?;
        descriptor.nonblocking()?;
        #[cfg(target_vendor = "apple")]
        descriptor.write_integer_option(libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)?;
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let released = state.owner.take();
        // OTP inet_ctl_fdopen overwrites s/event and sets prebound. The old
        // ordinal remains usable by its caller after this Port is closed.
        if let Some(socket) = released {
            let _ = socket.into_raw_fd();
        }
        state.descriptor = descriptor;
        state.supplied_type = Some(supplied_type);
        state.read = read;
        state.write = write;
        Ok(())
    }

    // The caller wakes this only after releasing the role and selection guards.
    // No waiter means no selected reader is created by a role change.
    pub(crate) fn read_waker(&self) -> Option<std::task::Waker> {
        self.selection
            .lock()
            .expect("classic selection poisoned")
            .read_wait
            .as_ref()
            .and_then(|wait| wait.waker.clone())
    }

    pub(crate) fn set_ignored(&self, ignored: bool) -> io::Result<()> {
        let (read, write) = {
            let mut state = self.selection.lock().expect("classic selection poisoned");
            if state.ignored == ignored {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            state.ignored = ignored;
            if ignored {
                (None, None)
            } else {
                (
                    state.read_wait.take().and_then(|wait| wait.waker),
                    state.write_wait.take().and_then(|wait| wait.waker),
                )
            }
        };
        if let Some(waker) = read {
            waker.wake();
        }
        if let Some(waker) = write {
            waker.wake();
        }
        Ok(())
    }

    pub(crate) async fn async_io<T>(
        &self,
        interest: tokio::io::Interest,
        mut operation: impl FnMut() -> io::Result<T>,
    ) -> io::Result<T> {
        loop {
            match operation() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                result => return result,
            }
        }
        let queue = {
            let mut state = self.selection.lock().expect("classic selection poisoned");
            Self::register_owned_selection(&mut state)?;
            if interest.is_writable() {
                state.write.clone()
            } else {
                state.read.clone()
            }
        };
        queue.async_io(interest, operation).await
    }

    fn register_owned_selection(state: &mut SocketSelection) -> io::Result<()> {
        if matches!(state.read.as_ref(), SocketReadiness::Unregistered) {
            let queue = std::sync::Arc::new(SocketReadiness::Direct(
                tokio::io::unix::AsyncFd::new(state.descriptor)?,
            ));
            state.read = queue.clone();
            state.write = queue;
        }
        Ok(())
    }

    fn poll_io<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        write: bool,
        read_enabled: bool,
        retain_ready: bool,
        mut operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        use std::task::Poll;
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let mut wait = if write {
            state.write_wait.take()
        } else {
            state.read_wait.take()
        }
        .unwrap_or_else(|| SocketWait {
            queue: if write {
                state.write.clone()
            } else {
                state.read.clone()
            },
            first_attempt: Some(state.descriptor),
            waker: None,
        });
        wait.waker = Some(cx.waker().clone());
        loop {
            if (!write && !read_enabled)
                || state.ignored && (!write || wait.first_attempt.is_none())
            {
                if write {
                    state.write_wait = Some(wait);
                } else {
                    state.read_wait = Some(wait);
                }
                return Poll::Pending;
            }
            let descriptor = wait.first_attempt.take();
            let result = if let Some(descriptor) = descriptor {
                operation(descriptor)
            } else {
                if matches!(wait.queue.as_ref(), SocketReadiness::Unregistered) {
                    Self::register_owned_selection(&mut state)?;
                    wait.queue = if write {
                        state.write.clone()
                    } else {
                        state.read.clone()
                    };
                }
                match wait
                    .queue
                    .poll_attempt(cx, write, || operation(state.descriptor))
                {
                    Poll::Pending => {
                        if write {
                            state.write_wait = Some(wait);
                        } else {
                            state.read_wait = Some(wait);
                        }
                        return Poll::Pending;
                    }
                    Poll::Ready(result) => result,
                }
            };
            let descriptor = descriptor.unwrap_or(state.descriptor);
            match result {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    wait.first_attempt = Some(descriptor);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // Once the old subscription has qualified a retry, an
                    // empty replacement waits on its own queue rather than
                    // spinning on an unread old donor's level-triggered event.
                    if descriptor.0 == state.descriptor.0
                        && !std::sync::Arc::ptr_eq(
                            &wait.queue,
                            if write { &state.write } else { &state.read },
                        )
                    {
                        wait.queue = if write {
                            state.write.clone()
                        } else {
                            state.read.clone()
                        };
                    }
                }
                result => {
                    if retain_ready {
                        state.read_wait = Some(wait);
                    }
                    return Poll::Ready(result);
                }
            }
        }
    }

    pub(crate) fn poll_selected_input<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        enabled: bool,
        operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        self.poll_io(cx, false, enabled, true, operation)
    }

    // An already admitted stream reader can remain selected while FDOPEN
    // leaves the current driver Open. Preserve its same wait without a syscall.
    pub(crate) fn poll_read_when(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &mut [u8],
        read_enabled: bool,
    ) -> std::task::Poll<io::Result<usize>> {
        if bytes.is_empty() {
            return std::task::Poll::Ready(Ok(0));
        }
        self.poll_io(cx, false, read_enabled, false, |descriptor| {
            nix::sys::socket::recv(descriptor.0, bytes, nix::sys::socket::MsgFlags::empty())
                .map_err(|error| io::Error::from_raw_os_error(error as i32))
        })
    }

    pub(crate) fn poll_write(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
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
        self.poll_io(cx, true, true, false, |descriptor| {
            Self::send(descriptor, bytes, flags)
        })
    }
    fn send(
        descriptor: Nonowning,
        bytes: &[u8],
        flags: nix::sys::socket::MsgFlags,
    ) -> io::Result<usize> {
        nix::sys::socket::send(descriptor.0, bytes, flags)
            .map_err(|error| io::Error::from_raw_os_error(error as i32))
    }
    pub(crate) fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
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
        Self::send(self.descriptor(), bytes, flags)
    }
}

impl AsRawFd for ClassicSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.descriptor().0
    }
}

/// An ordinal supplied by Erlang. This is neither a Rust borrow nor an owner;
/// every operation asks the kernel to validate it again.
#[derive(Clone, Copy)]
pub(super) struct Nonowning(pub(super) RawFd);

impl AsRawFd for Nonowning {
    fn as_raw_fd(&self) -> RawFd {
        self.0
    }
}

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
    fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (server, client)
    }

    fn parked_read(
        socket: std::sync::Arc<ClassicSocket>,
    ) -> (
        tokio::task::JoinHandle<io::Result<Vec<u8>>>,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        let (started, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut started = Some(started);
            let mut bytes = [0; 32];
            let length = std::future::poll_fn(|cx| {
                let result = socket.poll_read_when(cx, &mut bytes, true);
                if result.is_pending()
                    && let Some(started) = started.take()
                {
                    let _ = started.send(());
                }
                result
            })
            .await?;
            Ok(bytes[..length].to_vec())
        });
        (task, ready)
    }

    #[tokio::test]
    async fn owned_open_registers_the_same_descriptor_after_connect() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let owned = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .unwrap();
        let descriptor = owned.as_raw_fd();
        let socket = ClassicSocket::try_owned_open(owned)
            .map_err(|(_, error)| error)
            .unwrap();
        assert!(matches!(
            socket.selection.lock().unwrap().read.as_ref(),
            SocketReadiness::Unregistered
        ));
        match socket
            .descriptor()
            .connect(&listener.local_addr().unwrap().into())
        {
            Ok(()) => {}
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(libc::EINPROGRESS) => {}
            Err(error) => panic!("original connect: {error}"),
        }
        let (mut peer, _) =
            tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
        let (read, waiting) = parked_read(socket.clone());
        tokio::time::timeout(std::time::Duration::from_secs(3), waiting)
            .await
            .unwrap()
            .unwrap();
        {
            let selected = socket.selection.lock().unwrap();
            assert!(matches!(selected.read.as_ref(), SocketReadiness::Direct(_)));
            assert!(std::sync::Arc::ptr_eq(&selected.read, &selected.write));
            assert_eq!(selected.owner.as_ref().unwrap().as_raw_fd(), descriptor);
        }
        peer.write_all(b"connected").await.unwrap();
        let bytes = tokio::time::timeout(std::time::Duration::from_secs(3), read)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b"connected");
        assert_eq!(socket.as_raw_fd(), descriptor);
    }

    #[tokio::test]
    async fn stale_readiness_rearms_the_original_waiter() {
        use std::io::{Read, Write};
        let (mut donor, mut peer) = pair();
        let socket = ClassicSocket::new(donor.as_raw_fd(), (1, 1)).unwrap();
        let queue = socket.selection.lock().unwrap().read.clone();
        peer.write_all(b"first").unwrap();
        // Keep AsyncFd's cached readiness while draining the actual event and
        // donor. The next read must clear the stale cache AND register again.
        let SocketReadiness::Prebound(queue) = queue.as_ref() else {
            panic!("donor requires independent readiness");
        };
        let cached = queue.readable().await.unwrap();
        assert!(queue.get_ref().ready().unwrap());
        let mut bytes = [0; 5];
        assert_eq!(donor.read(&mut bytes).unwrap(), 5);
        assert!(!queue.get_ref().ready().unwrap());
        drop(cached);
        let (reader, parked) = parked_read(socket);
        parked.await.unwrap();
        peer.write_all(b"second").unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), reader)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            b"second"
        );
    }

    #[tokio::test]
    async fn unignore_wakes_an_already_blocked_replaced_selection() {
        use std::io::Write;
        let (old, _old_peer) = pair();
        let (replacement, mut peer) = pair();
        let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
        let (reader, parked) = parked_read(socket.clone());
        parked.await.unwrap();
        socket.set_ignored(true).unwrap();
        socket.replace(replacement.as_raw_fd(), (1, 1)).unwrap();
        peer.write_all(b"replacement").unwrap();
        socket.set_ignored(false).unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), reader)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            b"replacement"
        );
    }
}
