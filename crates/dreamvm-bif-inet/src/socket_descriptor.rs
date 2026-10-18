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
    selected_read: Vec<SelectedSocketEvent>,
    selected_write: Vec<SelectedSocketEvent>,
    // The driver event mask survives FDOPEN independently of old registrations.
    write_interest: bool,
    read_wait: Option<ReadWait>,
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

    fn actual_ready(&self, cx: &mut std::task::Context<'_>, write: bool) -> io::Result<bool> {
        match self {
            Self::Unregistered => Ok(false),
            Self::Direct(queue) => match if write {
                queue.poll_write_ready(cx)
            } else {
                queue.poll_read_ready(cx)
            } {
                std::task::Poll::Pending => Ok(false),
                std::task::Poll::Ready(Ok(_)) => Ok(true),
                std::task::Poll::Ready(Err(error)) => Err(error),
            },
            Self::Prebound(queue) => queue.get_ref().ready(),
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

// These are admitted descriptor events, not caller or delivery-mode state.
// FDOPEN changes the current descriptor without withdrawing earlier events.
struct SelectedSocketEvent {
    descriptor: Nonowning,
    queue: std::sync::Arc<SocketReadiness>,
}

enum SelectionPhase {
    Initial(Nonowning),
    Selected,
    // An old selected event qualified but current I/O returned EAGAIN.
    // Current readiness wakes this same wait; it grants no eligibility.
    CurrentData(std::sync::Arc<SocketReadiness>),
}

struct ReadWait {
    phase: SelectionPhase,
    waker: Option<std::task::Waker>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteWaitOwner {
    Queued,
    Native,
}

enum WriteWaitPurpose {
    Writer(WriteWaitOwner),
    Connecting { parked: Option<ParkedWriter> },
}

struct ParkedWriter {
    owner: WriteWaitOwner,
    waker: Option<std::task::Waker>,
}

enum WritePhase {
    // A parked writer has not selected any descriptor by merely being polled.
    Initial,
    Selected,
    CurrentData(std::sync::Arc<SocketReadiness>),
}

struct SocketWait {
    purpose: WriteWaitPurpose,
    phase: WritePhase,
    waker: Option<std::task::Waker>,
}

pub(crate) struct QueuedWriteRetirement {
    _retired: RetiredQueuedWrite,
}

enum RetiredQueuedWrite {
    Wait { _wait: SocketWait },
    Parked { _parked: ParkedWriter },
}

/// The original CONNECT record lends the same output selection, not its half.
pub(crate) struct ClassicConnectSelection {
    socket: Option<std::sync::Arc<ClassicSocket>>,
    withdrawal_pending: bool,
}

impl Drop for ClassicConnectSelection {
    fn drop(&mut self) {
        if let Some(socket) = self.socket.take() {
            socket.finish_connect_selection(self.withdrawal_pending);
        }
    }
}

impl ClassicConnectSelection {
    // Retire after releasing the current-role guard. FDOPEN itself does not
    // withdraw output; a current Connected callback resumes its queued writer.
    pub(crate) fn release(mut self, withdraw_current: bool) {
        if let Some(socket) = self.socket.take() {
            socket.finish_connect_selection(withdraw_current && self.withdrawal_pending);
        }
    }

    // Withdraw the callback's current descriptor now. The return receipt may
    // wait for publication while FDOPEN installs a different current source.
    pub(crate) fn withdraw_current(&mut self) {
        let socket = self.socket.as_ref().expect("original output selection");
        let mut state = socket.selection.lock().expect("classic selection poisoned");
        ClassicSocket::withdraw_current_write(&mut state);
        self.withdrawal_pending = false;
    }

    pub(crate) fn poll_output(
        &self,
        cx: &mut std::task::Context<'_>,
        connecting: bool,
    ) -> std::task::Poll<io::Result<()>> {
        use std::task::Poll;
        let mut state = self
            .socket
            .as_ref()
            .expect("original output selection")
            .selection
            .lock()
            .expect("classic selection poisoned");
        let Some(wait) = state.write_wait.as_mut() else {
            return Poll::Pending;
        };
        if !matches!(wait.purpose, WriteWaitPurpose::Connecting { .. }) {
            return Poll::Pending;
        }
        wait.waker = Some(cx.waker().clone());
        if state.ignored {
            return Poll::Pending;
        }
        let current = state.descriptor;
        for selected in &state.selected_write {
            let result = selected.queue.poll_attempt(cx, true, || {
                if !connecting {
                    return Ok(());
                }
                match current.read_integer_option(libc::SOL_SOCKET, libc::SO_ERROR)? {
                    0 => Ok(()),
                    error => Err(io::Error::from_raw_os_error(error)),
                }
            });
            if result.is_ready() {
                return result;
            }
        }
        Poll::Pending
    }
}

/// Retires the exact passive selection before its original slot is released.
pub(crate) struct ClassicReadSelection(Option<std::sync::Arc<ClassicSocket>>);
impl ClassicReadSelection {
    // Current active input still owns this driver selection after a passive
    // operation retires. Release only the passive guard, not that selection.
    pub(crate) fn preserve_current(mut self) {
        drop(self.0.take());
    }
}
impl Drop for ClassicReadSelection {
    fn drop(&mut self) {
        let Some(socket) = self.0.take() else {
            return;
        };
        let mut state = socket.selection.lock().expect("classic selection poisoned");
        let current = state.descriptor.0;
        state
            .selected_read
            .retain(|selected| selected.descriptor.0 != current);
        state.read_wait = None;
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
        let mut selected_read = Vec::new();
        if selected_read.try_reserve_exact(1).is_err() {
            return Err((socket, io::Error::from_raw_os_error(libc::ENOMEM)));
        }
        let mut selected_write = Vec::new();
        if selected_write.try_reserve_exact(1).is_err() {
            return Err((socket, io::Error::from_raw_os_error(libc::ENOMEM)));
        }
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
            selected_read,
            selected_write,
        ))
    }

    fn prebound_queue(
        descriptor: Nonowning,
        write: bool,
    ) -> io::Result<std::sync::Arc<SocketReadiness>> {
        Ok(std::sync::Arc::new(SocketReadiness::Prebound(
            tokio::io::unix::AsyncFd::new(Readiness::new(descriptor, write)?)?,
        )))
    }

    fn queues(
        descriptor: Nonowning,
    ) -> io::Result<(
        std::sync::Arc<SocketReadiness>,
        std::sync::Arc<SocketReadiness>,
    )> {
        Ok((
            Self::prebound_queue(descriptor, false)?,
            Self::prebound_queue(descriptor, true)?,
        ))
    }

    fn with_owner(
        descriptor: Nonowning,
        owner: Option<socket2::Socket>,
    ) -> io::Result<std::sync::Arc<Self>> {
        let mut selected_read = Vec::new();
        selected_read
            .try_reserve_exact(1)
            .map_err(|_| io::Error::from_raw_os_error(libc::ENOMEM))?;
        let mut selected_write = Vec::new();
        selected_write
            .try_reserve_exact(1)
            .map_err(|_| io::Error::from_raw_os_error(libc::ENOMEM))?;
        let (read, write) = Self::queues(descriptor)?;
        descriptor.nonblocking()?;
        #[cfg(target_vendor = "apple")]
        descriptor.write_integer_option(libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)?;
        Ok(Self::from_selection(
            descriptor,
            owner,
            read,
            write,
            selected_read,
            selected_write,
        ))
    }

    fn from_selection(
        descriptor: Nonowning,
        owner: Option<socket2::Socket>,
        read: std::sync::Arc<SocketReadiness>,
        write: std::sync::Arc<SocketReadiness>,
        selected_read: Vec<SelectedSocketEvent>,
        selected_write: Vec<SelectedSocketEvent>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            selection: std::sync::Mutex::new(SocketSelection {
                descriptor,
                supplied_type: None,
                owner,
                read,
                write,
                selected_read,
                selected_write,
                write_interest: false,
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

    pub(crate) fn address_family(&self) -> Option<u8> {
        let state = self.selection.lock().expect("classic selection poisoned");
        state.supplied_type.map(|(family, _)| family).or_else(|| {
            state.descriptor.address(false).ok().and_then(|address| {
                if address.is_ipv4() {
                    Some(1)
                } else if address.is_ipv6() {
                    Some(2)
                } else if address.is_unix() {
                    Some(5)
                } else {
                    None
                }
            })
        })
    }

    // tcp_inet_flush tests the global FD_WRITE mask, not the surviving event
    // registrations. CONNECT can withdraw the current event while an older
    // selected descriptor still wakes after FDOPEN.
    pub(crate) fn has_write_interest(&self) -> bool {
        let state = self.selection.lock().expect("classic selection poisoned");
        state.write_interest && !state.ignored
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
        Self::select_current_read(&mut state);
        state.read_wait = Some(ReadWait {
            phase: SelectionPhase::Initial(state.descriptor),
            waker: None,
        });
        ClassicReadSelection(Some(self.clone()))
    }

    /// Lend an already admitted driver selection without replacing its phase.
    /// Fresh ACCEPT still uses begin_receive after its previous seat retires.
    pub(crate) fn retain_current_input(self: &std::sync::Arc<Self>) -> ClassicReadSelection {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        if state.read_wait.is_none() {
            Self::select_current_read(&mut state);
            state.read_wait = Some(ReadWait {
                phase: SelectionPhase::Initial(state.descriptor),
                waker: None,
            });
        }
        ClassicReadSelection(Some(self.clone()))
    }

    /// Admit fallible physical registration before active-mode publication.
    pub(crate) fn prepare_read_interest(&self) -> io::Result<()> {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        state
            .selected_read
            .try_reserve(1)
            .map_err(|_| io::Error::from_raw_os_error(libc::ENOMEM))?;
        Self::register_owned_selection(&mut state)
    }

    /// Apply inet_set_opts selection to the CURRENT event, retaining old events.
    /// active=true selects before waiting; once/multi requests a first attempt.
    /// The caller wakes the returned original waiter after releasing role locks.
    pub(crate) fn set_read_interest(
        &self,
        active: bool,
        attempt_current: bool,
    ) -> Option<std::task::Waker> {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let mut wait = state.read_wait.take().unwrap_or(ReadWait {
            phase: SelectionPhase::Selected,
            waker: None,
        });
        if active {
            Self::select_current_read(&mut state);
            wait.phase = if attempt_current {
                SelectionPhase::Initial(state.descriptor)
            } else {
                SelectionPhase::Selected
            };
        } else {
            let current = state.descriptor.0;
            state
                .selected_read
                .retain(|selected| selected.descriptor.0 != current);
            // A withdrawn current event cannot justify a delayed first read.
            wait.phase = SelectionPhase::Selected;
        }
        let wake = wait.waker.clone();
        state.read_wait = Some(wait);
        wake
    }

    pub(crate) fn has_selected_read(&self) -> bool {
        !self
            .selection
            .lock()
            .expect("classic selection poisoned")
            .selected_read
            .is_empty()
    }

    pub(crate) fn read_admission_pending(&self) -> bool {
        let state = self.selection.lock().expect("classic selection poisoned");
        !state.ignored
            && state
                .read_wait
                .as_ref()
                .is_some_and(|wait| matches!(wait.phase, SelectionPhase::Initial(_)))
    }

    /// Commit the validated FDOPEN callback without closing the overwritten fd.
    pub(crate) fn replace(&self, fd: RawFd, supplied_type: (u8, u8)) -> io::Result<()> {
        use std::os::fd::IntoRawFd;
        let descriptor = Nonowning(fd);
        let (read, write) = Self::queues(descriptor)?;
        let mut state = self.selection.lock().expect("classic selection poisoned");
        state
            .selected_read
            .try_reserve(1)
            .map_err(|_| io::Error::from_raw_os_error(libc::ENOMEM))?;
        state
            .selected_write
            .try_reserve(1)
            .map_err(|_| io::Error::from_raw_os_error(libc::ENOMEM))?;
        let original_read = state.read.clone();
        let original_write = state.write.clone();
        let old_read = if state.owner.is_some()
            && state
                .selected_read
                .iter()
                .any(|selected| std::sync::Arc::ptr_eq(&selected.queue, &original_read))
        {
            Some(Self::prebound_queue(state.descriptor, false)?)
        } else {
            None
        };
        let old_write = if state.owner.is_some()
            && state
                .selected_write
                .iter()
                .any(|selected| std::sync::Arc::ptr_eq(&selected.queue, &original_write))
        {
            Some(Self::prebound_queue(state.descriptor, true)?)
        } else {
            None
        };
        descriptor.nonblocking()?;
        #[cfg(target_vendor = "apple")]
        descriptor.write_integer_option(libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)?;
        if let Some(old_read) = old_read {
            for selected in &mut state.selected_read {
                if std::sync::Arc::ptr_eq(&selected.queue, &original_read) {
                    selected.queue = old_read.clone();
                }
            }
        }
        if let Some(old_write) = old_write {
            for selected in &mut state.selected_write {
                if std::sync::Arc::ptr_eq(&selected.queue, &original_write) {
                    selected.queue = old_write.clone();
                }
            }
        }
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
        let current = state.read.clone();
        if let Some(ReadWait {
            phase: SelectionPhase::CurrentData(queue),
            ..
        }) = &mut state.read_wait
        {
            // This queue is only a current-data wake. Actual admitted events
            // remain unchanged, including across repeated replacement.
            *queue = current;
        }
        let current = state.write.clone();
        if let Some(SocketWait {
            phase: WritePhase::CurrentData(queue),
            ..
        }) = &mut state.write_wait
        {
            *queue = current;
        }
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

    pub(crate) fn write_waker(&self) -> Option<std::task::Waker> {
        self.selection
            .lock()
            .expect("classic selection poisoned")
            .write_wait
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
                // INET_REQ_IGNOREFD withdraws FD_WRITE. A later output
                // admission can retain new interest for unignore.
                state.write_interest = false;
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
            for selected in &mut state.selected_read {
                if std::sync::Arc::ptr_eq(&selected.queue, &state.read) {
                    selected.queue = queue.clone();
                }
            }
            for selected in &mut state.selected_write {
                if std::sync::Arc::ptr_eq(&selected.queue, &state.write) {
                    selected.queue = queue.clone();
                }
            }
            state.read = queue.clone();
            state.write = queue;
        }
        Ok(())
    }

    fn select_current_read(state: &mut SocketSelection) {
        if state
            .selected_read
            .iter()
            .any(|selected| selected.descriptor.0 == state.descriptor.0)
        {
            return;
        }
        assert!(
            state.selected_read.len() < state.selected_read.capacity(),
            "read event storage precedes descriptor admission"
        );
        state.selected_read.push(SelectedSocketEvent {
            descriptor: state.descriptor,
            queue: state.read.clone(),
        });
    }

    fn select_current_write(state: &mut SocketSelection) {
        state.write_interest = true;
        if state
            .selected_write
            .iter()
            .any(|selected| selected.descriptor.0 == state.descriptor.0)
        {
            return;
        }
        assert!(
            state.selected_write.len() < state.selected_write.capacity(),
            "write event storage precedes descriptor admission"
        );
        state.selected_write.push(SelectedSocketEvent {
            descriptor: state.descriptor,
            queue: state.write.clone(),
        });
    }

    // Read-event custody belongs to the driver selection, independently of a
    // caller's token. A current-data wake only avoids spinning after an old
    // event qualifies EAGAIN; the retained event must still be actually ready.
    fn poll_read_input<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        enabled: bool,
        operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        self.poll_read_input_policy(cx, enabled, false, operation)
    }

    pub(crate) fn poll_datagram_input<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        passive: bool,
        operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        self.poll_read_input_policy(cx, true, passive, operation)
    }

    fn poll_read_input_policy<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        enabled: bool,
        select_on_eagain: bool,
        mut operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        use std::task::Poll;
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let mut wait = state.read_wait.take().unwrap_or_else(|| {
            Self::select_current_read(&mut state);
            ReadWait {
                phase: SelectionPhase::Initial(state.descriptor),
                waker: None,
            }
        });
        wait.waker = Some(cx.waker().clone());
        loop {
            if !enabled || state.ignored {
                state.read_wait = Some(wait);
                return Poll::Pending;
            }
            Self::register_owned_selection(&mut state)?;
            let phase = std::mem::replace(&mut wait.phase, SelectionPhase::Selected);
            let (attempted, result) = match phase {
                SelectionPhase::Initial(descriptor) => (descriptor, operation(descriptor)),
                SelectionPhase::Selected => {
                    let current = state.descriptor;
                    let mut result = None;
                    for selected in &state.selected_read {
                        if let Poll::Ready(ready) = selected
                            .queue
                            .poll_attempt(cx, false, || operation(current))
                        {
                            result = Some(ready);
                            break;
                        }
                    }
                    let Some(result) = result else {
                        state.read_wait = Some(wait);
                        return Poll::Pending;
                    };
                    (current, result)
                }
                SelectionPhase::CurrentData(queue) => {
                    let mut eligible = false;
                    for selected in &state.selected_read {
                        eligible |= selected.queue.actual_ready(cx, false)?;
                    }
                    if !eligible {
                        // Arm the actual old-source wakers, not the proxy's
                        // already-ready current data, before parking again.
                        continue;
                    }
                    match queue.poll_attempt(cx, false, || operation(state.descriptor)) {
                        Poll::Pending => {
                            wait.phase = SelectionPhase::CurrentData(queue);
                            state.read_wait = Some(wait);
                            return Poll::Pending;
                        }
                        Poll::Ready(result) => (state.descriptor, result),
                    }
                }
            };
            match result {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    wait.phase = SelectionPhase::Initial(attempted);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // packet_inet_input reselects the CURRENT descriptor on
                    // passive EAGAIN. TCP and active UDP retain their event.
                    if select_on_eagain {
                        Self::select_current_read(&mut state);
                    }
                    wait.phase = SelectionPhase::CurrentData(state.read.clone());
                }
                result => {
                    state.read_wait = Some(wait);
                    return Poll::Ready(result);
                }
            }
        }
    }

    fn poll_write_input<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        enabled: bool,
        owner: WriteWaitOwner,
        mut operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        use std::task::Poll;
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let mut wait = state.write_wait.take().unwrap_or_else(|| SocketWait {
            purpose: WriteWaitPurpose::Writer(owner),
            phase: WritePhase::Initial,
            waker: None,
        });
        if let WriteWaitPurpose::Connecting { parked } = &mut wait.purpose {
            if parked.is_none() {
                wait.phase = WritePhase::Initial;
            }
            *parked = Some(ParkedWriter {
                owner,
                waker: Some(cx.waker().clone()),
            });
            state.write_wait = Some(wait);
            return Poll::Pending;
        }
        wait.purpose = WriteWaitPurpose::Writer(owner);
        wait.waker = Some(cx.waker().clone());
        loop {
            if !enabled || (state.ignored && !matches!(wait.phase, WritePhase::Initial)) {
                state.write_wait = Some(wait);
                return Poll::Pending;
            }
            let phase = std::mem::replace(&mut wait.phase, WritePhase::Selected);
            let (attempted, initial, result) = match phase {
                WritePhase::Initial => (state.descriptor, true, operation(state.descriptor)),
                WritePhase::Selected => {
                    Self::register_owned_selection(&mut state)?;
                    let current = state.descriptor;
                    let mut result = None;
                    for selected in &state.selected_write {
                        if let Poll::Ready(ready) =
                            selected.queue.poll_attempt(cx, true, || operation(current))
                        {
                            result = Some(ready);
                            break;
                        }
                    }
                    let Some(result) = result else {
                        state.write_wait = Some(wait);
                        return Poll::Pending;
                    };
                    (current, false, result)
                }
                WritePhase::CurrentData(queue) => {
                    let mut eligible = false;
                    for selected in &state.selected_write {
                        eligible |= selected.queue.actual_ready(cx, true)?;
                    }
                    if !eligible {
                        continue;
                    }
                    match queue.poll_attempt(cx, true, || operation(state.descriptor)) {
                        Poll::Pending => {
                            wait.phase = WritePhase::CurrentData(queue);
                            state.write_wait = Some(wait);
                            return Poll::Pending;
                        }
                        Poll::Ready(result) => (state.descriptor, false, result),
                    }
                }
            };
            let mut result = result;
            while result
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::Interrupted)
            {
                result = operation(attempted);
            }
            match result {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if initial {
                        Self::select_current_write(&mut state);
                    }
                    wait.phase = WritePhase::CurrentData(state.write.clone());
                }
                result => {
                    // Progress and errors both retain the original retirement
                    // purpose until queued-zero or native-scope cleanup.
                    if result.is_ok() && initial {
                        // A successful initial syscall has not selected
                        // output yet. Keep attempting until actual EAGAIN.
                        wait.phase = WritePhase::Initial;
                    }
                    state.write_wait = Some(wait);
                    return Poll::Ready(result);
                }
            }
        }
    }

    pub(crate) fn clear_queued_write(&self) -> Option<QueuedWriteRetirement> {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let wait = state.write_wait.as_mut()?;
        match &mut wait.purpose {
            WriteWaitPurpose::Connecting { parked } => {
                if parked
                    .as_ref()
                    .is_some_and(|writer| writer.owner == WriteWaitOwner::Queued)
                {
                    return parked.take().map(|parked| QueuedWriteRetirement {
                        _retired: RetiredQueuedWrite::Parked { _parked: parked },
                    });
                }
                None
            }
            WriteWaitPurpose::Writer(WriteWaitOwner::Queued) => {
                let retired = state.write_wait.take().map(|wait| QueuedWriteRetirement {
                    _retired: RetiredQueuedWrite::Wait { _wait: wait },
                });
                Self::withdraw_current_write(&mut state);
                retired
            }
            WriteWaitPurpose::Writer(WriteWaitOwner::Native) => None,
        }
    }

    pub(crate) fn begin_native_write(&self) {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        if let Some(wait) = state.write_wait.as_mut() {
            match &mut wait.purpose {
                WriteWaitPurpose::Writer(owner) => *owner = WriteWaitOwner::Native,
                WriteWaitPurpose::Connecting { parked } => {
                    if parked.is_none() {
                        wait.phase = WritePhase::Initial;
                    }
                    let writer = parked.get_or_insert(ParkedWriter {
                        owner: WriteWaitOwner::Native,
                        waker: None,
                    });
                    writer.owner = WriteWaitOwner::Native;
                }
            }
        }
    }

    pub(crate) fn finish_native_write(&self, queued: bool) {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        let Some(wait) = state.write_wait.as_mut() else {
            return;
        };
        match &mut wait.purpose {
            WriteWaitPurpose::Connecting { parked } => {
                if queued {
                    let writer = parked.get_or_insert(ParkedWriter {
                        owner: WriteWaitOwner::Queued,
                        waker: None,
                    });
                    writer.owner = WriteWaitOwner::Queued;
                } else {
                    *parked = None;
                }
            }
            WriteWaitPurpose::Writer(owner) if queued => *owner = WriteWaitOwner::Queued,
            WriteWaitPurpose::Writer(_) => {
                state.write_wait = None;
                Self::withdraw_current_write(&mut state);
            }
        }
    }

    pub(crate) fn withdraw_write_interest(&self) -> Option<std::task::Waker> {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        Self::withdraw_current_write(&mut state);
        state
            .write_wait
            .as_ref()
            .and_then(|wait| wait.waker.clone())
    }

    fn withdraw_current_write(state: &mut SocketSelection) {
        state.write_interest = false;
        let current = state.descriptor.0;
        state
            .selected_write
            .retain(|selected| selected.descriptor.0 != current);
    }

    // The accepted bank request has already reserved its reply and token seat.
    // Prepare every fallible registration before the one connect syscall.
    pub(crate) fn start_connect(
        self: &std::sync::Arc<Self>,
        address: &socket2::SockAddr,
    ) -> io::Result<Option<ClassicConnectSelection>> {
        let mut state = self.selection.lock().expect("classic selection poisoned");
        if state
            .write_wait
            .as_ref()
            .is_some_and(|wait| matches!(wait.purpose, WriteWaitPurpose::Connecting { .. }))
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        state
            .selected_write
            .try_reserve(1)
            .map_err(|_| io::Error::from_raw_os_error(libc::ENOMEM))?;
        Self::register_owned_selection(&mut state)?;
        match state.descriptor.connect(address) {
            Ok(()) => Ok(None),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(libc::EINPROGRESS) =>
            {
                Self::select_current_write(&mut state);
                let (parked, phase) = match state.write_wait.take() {
                    Some(wait) => {
                        let WriteWaitPurpose::Writer(owner) = wait.purpose else {
                            unreachable!("qualified original wait")
                        };
                        (
                            Some(ParkedWriter {
                                owner,
                                waker: wait.waker,
                            }),
                            wait.phase,
                        )
                    }
                    None => (None, WritePhase::Selected),
                };
                let mut wait = SocketWait {
                    purpose: WriteWaitPurpose::Connecting { parked: None },
                    phase,
                    waker: None,
                };
                wait.purpose = WriteWaitPurpose::Connecting { parked };
                state.write_wait = Some(wait);
                Ok(Some(ClassicConnectSelection {
                    socket: Some(self.clone()),
                    withdrawal_pending: true,
                }))
            }
            Err(error) => Err(error),
        }
    }

    fn finish_connect_selection(&self, withdraw_current: bool) {
        let wake = {
            let mut state = self.selection.lock().expect("classic selection poisoned");
            let Some(mut wait) = state.write_wait.take() else {
                return;
            };
            let WriteWaitPurpose::Connecting { parked } = wait.purpose else {
                state.write_wait = Some(wait);
                return;
            };
            if withdraw_current || parked.is_none() {
                Self::withdraw_current_write(&mut state);
            }
            if let Some(writer) = parked {
                wait.purpose = WriteWaitPurpose::Writer(writer.owner);
                wait.waker = writer.waker;
                let wake = wait.waker.clone();
                state.write_wait = Some(wait);
                wake
            } else {
                None
            }
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }

    pub(crate) fn poll_selected_input<T>(
        &self,
        cx: &mut std::task::Context<'_>,
        enabled: bool,
        operation: impl FnMut(Nonowning) -> io::Result<T>,
    ) -> std::task::Poll<io::Result<T>> {
        self.poll_read_input(cx, enabled, operation)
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
        self.poll_read_input(cx, read_enabled, |descriptor| {
            nix::sys::socket::recv(descriptor.0, bytes, nix::sys::socket::MsgFlags::empty())
                .map_err(|error| io::Error::from_raw_os_error(error as i32))
        })
    }

    pub(crate) fn poll_write(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
        enabled: bool,
    ) -> std::task::Poll<io::Result<usize>> {
        self.poll_write_owned(cx, bytes, enabled, WriteWaitOwner::Native)
    }

    pub(crate) fn poll_queued_write(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
        enabled: bool,
    ) -> std::task::Poll<io::Result<usize>> {
        self.poll_write_owned(cx, bytes, enabled, WriteWaitOwner::Queued)
    }

    fn poll_write_owned(
        &self,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
        enabled: bool,
        owner: WriteWaitOwner,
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
        self.poll_write_input(cx, enabled, owner, |descriptor| {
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
        let mut state = self.selection.lock().expect("classic selection poisoned");
        if state.write_wait.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let result = Self::send(state.descriptor, bytes, flags);
        let queued_tail = match &result {
            Ok(written) => *written < bytes.len(),
            Err(error) => matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ),
        };
        if queued_tail && state.write_wait.is_none() {
            // tcp_sendv selects the original descriptor after a partial write,
            // EAGAIN or EINTR, before acknowledging the queued remainder.
            // A detached writer or FDOPEN must not move that first selection.
            Self::select_current_write(&mut state);
            state.write_wait = Some(SocketWait {
                purpose: WriteWaitPurpose::Writer(WriteWaitOwner::Queued),
                phase: WritePhase::Selected,
                waker: None,
            });
        }
        result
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

    #[tokio::test]
    async fn first_write_eagain_retains_original_event_before_replacement() {
        first_write_retains_original_event(false).await;
    }

    #[tokio::test]
    async fn first_partial_write_retains_original_event_before_replacement() {
        first_write_retains_original_event(true).await;
    }

    async fn first_write_retains_original_event(partial: bool) {
        use std::io::Read;
        let (old, mut old_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (current, mut current_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let socket = ClassicSocket::new(old.as_raw_fd(), (5, 1)).unwrap();
        socket
            .descriptor()
            .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
            .unwrap();
        let filled = if partial {
            let bytes = vec![3; 1 << 20];
            let written = socket.try_write(&bytes).unwrap();
            assert!(written > 0 && written < bytes.len(), "real partial write");
            written
        } else {
            let bytes = [3; 4096];
            let mut filled = 0;
            loop {
                match socket.try_write(&bytes) {
                    Ok(n) => {
                        assert!(n > 0);
                        filled += n;
                        assert!(filled <= 1 << 20);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    result => panic!("bounded physical fill: {result:?}"),
                }
            }
            filled
        };
        socket.replace(current.as_raw_fd(), (5, 1)).unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| socket.poll_write(cx, b"current", true)),
            )
            .await
            .is_err(),
            "current writable donor cannot replace the original output event"
        );
        old_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut drained = vec![0; filled];
        old_peer.read_exact(&mut drained).unwrap();
        assert!(drained.iter().all(|byte| *byte == 3));
        assert_eq!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                std::future::poll_fn(|cx| socket.poll_write(cx, b"current", true)),
            )
            .await
            .unwrap()
            .unwrap(),
            7
        );
        current_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut result = [0; 7];
        current_peer.read_exact(&mut result).unwrap();
        assert_eq!(&result, b"current");
        drop(socket);
        assert!(old.peer_addr().is_ok());
        assert!(current.peer_addr().is_ok());
    }

    #[tokio::test]
    async fn unattempted_writer_uses_current_descriptor_after_role_park() {
        use std::io::Read;
        let (old, mut old_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (current, mut current_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let socket = ClassicSocket::new(old.as_raw_fd(), (5, 1)).unwrap();
        assert!(
            std::future::poll_fn(|cx| {
                std::task::Poll::Ready(socket.poll_write(cx, b"new", false).is_pending())
            })
            .await
        );
        socket.replace(current.as_raw_fd(), (5, 1)).unwrap();
        assert_eq!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                std::future::poll_fn(|cx| socket.poll_write(cx, b"new", true))
            )
            .await
            .unwrap()
            .unwrap(),
            3
        );
        old_peer.set_nonblocking(true).unwrap();
        assert_eq!(
            old_peer.read(&mut [0; 3]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        current_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut result = [0; 3];
        current_peer.read_exact(&mut result).unwrap();
        assert_eq!(&result, b"new");
    }

    #[tokio::test]
    async fn repeated_write_replacement_preserves_selection_and_retargets_current_wake() {
        use std::io::{Read, Write};
        fn fill(mut write: impl FnMut(&[u8]) -> io::Result<usize>) -> usize {
            let mut filled = 0;
            loop {
                match write(&[3; 4096]) {
                    Ok(n) => {
                        assert!(n > 0);
                        filled += n;
                        assert!(filled <= 1 << 20);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return filled,
                    result => panic!("bounded physical fill: {result:?}"),
                }
            }
        }
        let (old, mut old_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (mut middle, mut middle_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (current, mut current_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let socket = ClassicSocket::new(old.as_raw_fd(), (5, 1)).unwrap();
        socket
            .descriptor()
            .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
            .unwrap();
        let filled = fill(|bytes| socket.try_write(bytes));
        middle.set_nonblocking(true).unwrap();
        Nonowning(middle.as_raw_fd())
            .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
            .unwrap();
        let middle_filled = fill(|bytes| middle.write(bytes));
        socket.replace(middle.as_raw_fd(), (5, 1)).unwrap();
        old_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        old_peer.read_exact(&mut vec![0; filled]).unwrap();
        let mut interrupted = false;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| {
                    socket.poll_write_input(cx, true, WriteWaitOwner::Queued, |descriptor| {
                        if !interrupted {
                            interrupted = true;
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        ClassicSocket::send(
                            descriptor,
                            b"current",
                            nix::sys::socket::MsgFlags::empty(),
                        )
                    })
                }),
            )
            .await
            .is_err(),
            "the old selected event qualifies only an EAGAIN on the full middle donor"
        );
        let mut old_writer = &old;
        let refilled = fill(|bytes| old_writer.write(bytes));
        socket.replace(current.as_raw_fd(), (5, 1)).unwrap();
        middle_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        middle_peer.read_exact(&mut vec![0; middle_filled]).unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| socket.poll_write(cx, b"current", true)),
            )
            .await
            .is_err(),
            "the proxy's old donor never acquired independent write selection"
        );
        old_peer.read_exact(&mut vec![0; refilled]).unwrap();
        assert_eq!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                std::future::poll_fn(|cx| socket.poll_write(cx, b"current", true)),
            )
            .await
            .unwrap()
            .unwrap(),
            7,
            "a quiet middle donor cannot strand the same writer after replacement"
        );
        current_peer
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut result = [0; 7];
        current_peer.read_exact(&mut result).unwrap();
        assert_eq!(&result, b"current");
        drop(socket);
        assert!(old.peer_addr().is_ok());
        assert!(middle.peer_addr().is_ok());
        assert!(current.peer_addr().is_ok());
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
    async fn logical_write_interest_withdrawal_preserves_old_descriptor_events() {
        let (old, _old_peer) = pair();
        let (replacement, _replacement_peer) = pair();
        let socket = ClassicSocket::new(old.as_raw_fd(), (5, 1)).unwrap();
        {
            let mut state = socket.selection.lock().unwrap();
            ClassicSocket::select_current_write(&mut state);
        }
        assert!(socket.has_write_interest());
        socket.replace(replacement.as_raw_fd(), (5, 1)).unwrap();
        {
            let mut state = socket.selection.lock().unwrap();
            ClassicSocket::select_current_write(&mut state);
            ClassicSocket::withdraw_current_write(&mut state);
            assert_eq!(state.selected_write.len(), 1);
            assert_eq!(state.selected_write[0].descriptor.0, old.as_raw_fd());
        }
        assert!(!socket.has_write_interest());
        socket.replace(old.as_raw_fd(), (5, 1)).unwrap();
        assert!(!socket.has_write_interest());
        {
            let mut state = socket.selection.lock().unwrap();
            // Re-selecting the retained fd changes the logical mask even
            // though its original physical registration already exists.
            ClassicSocket::select_current_write(&mut state);
            assert_eq!(state.selected_write.len(), 1);
        }
        assert!(socket.has_write_interest());
        socket.set_ignored(true).unwrap();
        assert!(!socket.has_write_interest());
        socket.set_ignored(false).unwrap();
        assert!(!socket.has_write_interest());
        socket.set_ignored(true).unwrap();
        {
            let mut state = socket.selection.lock().unwrap();
            ClassicSocket::select_current_write(&mut state);
        }
        assert!(!socket.has_write_interest());
        socket.set_ignored(false).unwrap();
        assert!(socket.has_write_interest());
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

    #[tokio::test]
    async fn current_data_wake_requires_the_retained_source_to_remain_ready() {
        use std::future::Future;
        use std::io::{Read, Write};
        use std::task::Poll;
        let (mut old, mut old_peer) = pair();
        let (replacement, mut peer) = pair();
        let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
        let source = socket.clone();
        let read = async move {
            let mut bytes = [0; 32];
            let length =
                std::future::poll_fn(|cx| source.poll_read_when(cx, &mut bytes, true)).await?;
            Ok::<_, io::Error>(bytes[..length].to_vec())
        };
        tokio::pin!(read);
        assert!(std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await);
        let observed = socket.selection.lock().unwrap().read.clone();
        let SocketReadiness::Prebound(observe) = observed.as_ref() else {
            panic!("the original donor uses independent readiness");
        };
        socket.replace(replacement.as_raw_fd(), (1, 1)).unwrap();
        old_peer.write_all(b"edge").unwrap();
        drop(
            tokio::time::timeout(std::time::Duration::from_secs(2), observe.readable())
                .await
                .unwrap()
                .unwrap(),
        );
        // The old event qualifies current EAGAIN and admits the data wake.
        assert!(std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await);
        let mut old_bytes = [0; 4];
        old.read_exact(&mut old_bytes).unwrap();
        peer.write_all(b"retained").unwrap();
        let replacement_ready = tokio::io::unix::AsyncFd::new(
            Readiness::new(Nonowning(replacement.as_raw_fd()), false).unwrap(),
        )
        .unwrap();
        drop(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                replacement_ready.readable(),
            )
            .await
            .unwrap()
            .unwrap(),
        );
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await,
            "current data cannot replace the now-consumed original event"
        );
        let mut peek = [0];
        assert_eq!(replacement.peek(&mut peek).unwrap(), 1);
        assert_eq!(peek, [b'r']);
        old_peer.write_all(b"next").unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), read)
                .await
                .unwrap()
                .unwrap(),
            b"retained"
        );
    }

    #[tokio::test]
    async fn repeated_replacement_retargets_only_the_current_data_wake() {
        use std::future::Future;
        use std::io::Write;
        use std::task::Poll;
        let (old, mut old_peer) = pair();
        let (middle, _middle_peer) = pair();
        let (current, mut peer) = pair();
        let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
        let source = socket.clone();
        let read = async move {
            let mut bytes = [0; 32];
            let length =
                std::future::poll_fn(|cx| source.poll_read_when(cx, &mut bytes, true)).await?;
            Ok::<_, io::Error>(bytes[..length].to_vec())
        };
        tokio::pin!(read);
        assert!(std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await);
        let observed = socket.selection.lock().unwrap().read.clone();
        let SocketReadiness::Prebound(observe) = observed.as_ref() else {
            panic!("the original donor uses independent readiness");
        };
        socket.replace(middle.as_raw_fd(), (1, 1)).unwrap();
        old_peer.write_all(b"selected").unwrap();
        drop(
            tokio::time::timeout(std::time::Duration::from_secs(2), observe.readable())
                .await
                .unwrap()
                .unwrap(),
        );
        // The admitted F1 event qualifies EAGAIN on F2, installing a data wake.
        assert!(std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await);
        socket.replace(current.as_raw_fd(), (1, 1)).unwrap();
        assert!(std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await);
        peer.write_all(b"current").unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), read)
                .await
                .expect("current data wake follows the second replacement")
                .unwrap(),
            b"current"
        );
    }
    #[tokio::test]
    async fn active_current_selection_withdraws_without_replacing_old_event() {
        use std::io::Write;
        use std::task::Poll;
        let old = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (current, mut peer) = pair();
        let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
        let mut bytes = [0; 32];
        assert!(
            std::future::poll_fn(|cx| {
                Poll::Ready(
                    socket
                        .poll_read_input(cx, true, Nonowning::accept)
                        .is_pending(),
                )
            })
            .await
        );
        socket.replace(current.as_raw_fd(), (1, 1)).unwrap();
        socket.prepare_read_interest().unwrap();
        if let Some(wake) = socket.set_read_interest(true, false) {
            wake.wake();
        }
        // Lending the input after SETOPTS must retain its admitted phase.
        let _selection = socket.retain_current_input();
        peer.write_all(b"fresh").unwrap();
        let length = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            std::future::poll_fn(|cx| socket.poll_read_when(cx, &mut bytes, true)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&bytes[..length], b"fresh");
        if let Some(wake) = socket.set_read_interest(false, false) {
            wake.wake();
        }
        peer.write_all(b"retained").unwrap();
        let observed = socket.selection.lock().unwrap().read.clone();
        let SocketReadiness::Prebound(observe) = observed.as_ref() else {
            panic!("the current donor uses independent readiness");
        };
        drop(
            tokio::time::timeout(std::time::Duration::from_secs(2), observe.readable())
                .await
                .unwrap()
                .unwrap(),
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| socket.poll_read_when(cx, &mut bytes, true)),
            )
            .await
            .is_err()
        );
        let _old_ready = std::net::TcpStream::connect(old.local_addr().unwrap()).unwrap();
        let length = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            std::future::poll_fn(|cx| socket.poll_read_when(cx, &mut bytes, true)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&bytes[..length], b"retained");
    }
}
