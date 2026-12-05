//! `PipeWaker`: eventfd / socketpair-based interrupt for
//! [`Adapter::poll`](crate::Adapter::poll).
//!
//! Implements the waker half of the [`Adapter::waker()`](crate::Adapter::waker)
//! contract.
//!
//! # Platform strategy
//!
//! - **Linux / Android / FreeBSD** (`cfg(any(target_os = "linux", target_os = "android",
//!   target_os = "freebsd"))`): `eventfd(2)`. One kernel object (held as two
//!   owned descriptors: the original in the adapter and a duplicate shared by
//!   wakers), no read/write side distinction, no SIGPIPE possible.
//!   `write(1u64)` signals; `read()` drains. Multiple writes before a read
//!   coalesce into a single event counter (level-triggered, as the waker
//!   contract requires).
//!
//! - **Other POSIX (macOS, illumos, ...)**: `socketpair(AF_UNIX, SOCK_STREAM)`.
//!   The adapter holds the read end; wakers share the write end via
//!   `Arc<OwnedFd>`. Writing uses `send(2)` with `MSG_NOSIGNAL` so a
//!   post-drop write returns `EPIPE` instead of raising `SIGPIPE`. The error
//!   is silently swallowed.
//!
//! Signalling and draining never panic and surface no error: the only
//! fallible operation is construction, which reports OS descriptor
//! allocation failures to the caller.

use std::io;
use std::os::unix::io::{BorrowedFd, OwnedFd};
use std::sync::Arc;

use crate::AdapterWaker;

// ---------------------------------------------------------------------------
// PipeWaker
// ---------------------------------------------------------------------------

/// Write-end handle for the wakeup descriptor held by [`crate::blocking::DistConnection`].
///
/// Calling [`wake`](PipeWaker::wake) writes one byte / counter-increment to
/// the underlying eventfd or socketpair, interrupting any readiness wait that
/// is watching the read end inside `DistConnection::poll`.
///
/// Cheap to clone: the inner `Arc<OwnedFd>` is reference-counted; each clone
/// shares ownership of the same write-end file descriptor.
#[derive(Clone)]
pub struct PipeWaker {
    /// Write end of the wakeup descriptor, shared via Arc.
    ///
    /// On Linux/FreeBSD this is a duplicate of the eventfd descriptor (the
    /// kernel object is a single counter; no read/write distinction). On
    /// other POSIX platforms this is the write end of a
    /// `socketpair(AF_UNIX, SOCK_STREAM)` pair.
    pub(crate) tx: Arc<OwnedFd>,
}

impl PipeWaker {
    /// Construct a `PipeWaker` from an `Arc<OwnedFd>` write-end reference.
    ///
    /// Used by adapter modules that hold the write end themselves
    /// (e.g. `crate::blocking::tls`).
    pub fn from_tx(tx: Arc<OwnedFd>) -> Self {
        Self { tx }
    }
}

impl AdapterWaker for PipeWaker {
    fn wake(&self) {
        // Signal the wakeup descriptor. Errors are intentionally swallowed:
        // - eventfd: the only failure is EAGAIN (counter would overflow u64),
        //   which is unreachable in practice.
        // - socketpair: EPIPE if the adapter (read end) is already closed --
        //   a valid post-drop condition per ADR 0030's drop-semantics section.
        //   MSG_NOSIGNAL prevents the OS from raising SIGPIPE.
        platform::signal_wakeup(&self.tx);
    }
}

// ---------------------------------------------------------------------------
// WakeupPipe -- construction helper for DistConnection
// ---------------------------------------------------------------------------

/// A wakeup descriptor pair: the read end stays in the adapter; the write end
/// is shared by wakers.
pub struct WakeupPipe {
    /// Read end -- held by the adapter, watched by the readiness wait inside `poll`.
    pub rx: OwnedFd,
    /// Write end -- given to wakers via `Arc`.
    pub tx: Arc<OwnedFd>,
}

impl WakeupPipe {
    /// Create a new wakeup descriptor pair.
    ///
    /// Prefers `eventfd(2)` on Linux/Android/FreeBSD; falls back to
    /// `socketpair(AF_UNIX, SOCK_STREAM)` on other POSIX targets. Returns the
    /// OS error when the descriptor cannot be allocated (fd exhaustion) so
    /// connection construction can surface it as a typed error instead of
    /// unwinding.
    ///
    /// # Errors
    ///
    /// Propagates the `io::Error` from `eventfd(2)` / `socketpair(2)` /
    /// `dup(2)` -- in practice only resource exhaustion (`EMFILE`, `ENFILE`).
    pub fn new() -> io::Result<Self> {
        platform::create_wakeup_pipe()
    }
}

// ---------------------------------------------------------------------------
// Drain helper used inside DistConnection::poll
// ---------------------------------------------------------------------------

/// Drain the wakeup fd after the readiness wait signals it is readable.
///
/// For eventfd: reads and discards the u64 counter.
/// For socketpair: reads and discards up to 64 bytes (any accumulated single-
/// byte writes since the last drain).
///
/// Ignores errors: a drain failure on a wakeup-only fd is not fatal; it just
/// means the next readiness wait will return immediately again with the fd
/// still readable.
pub fn drain_wakeup(rx: BorrowedFd<'_>) {
    platform::drain_wakeup(rx);
}

// ---------------------------------------------------------------------------
// Platform-specific implementations
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
mod platform {
    use std::io;
    use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};
    use std::sync::Arc;

    use nix::sys::eventfd::{EfdFlags, EventFd};

    use super::WakeupPipe;

    pub(super) fn create_wakeup_pipe() -> io::Result<WakeupPipe> {
        let efd = EventFd::from_flags(EfdFlags::EFD_CLOEXEC).map_err(io::Error::from)?;
        // One kernel eventfd object behind two owned descriptors: rx keeps
        // the original, tx keeps a `try_clone` duplicate. The Arc shares the
        // tx descriptor handle across wakers; the kernel object is the
        // single read and write side.
        let owned: OwnedFd = efd.into();
        let tx_fd = owned.try_clone()?;
        Ok(WakeupPipe {
            rx: owned,
            tx: Arc::new(tx_fd),
        })
    }

    pub(super) fn signal_wakeup(tx: &Arc<OwnedFd>) {
        // Write 1 to the eventfd counter. Level-triggered: multiple writes
        // before a read accumulate in the counter and a single read drains
        // all of them. Error (only EAGAIN for semaphore-mode overflow; not
        // applicable here) is silently swallowed.
        let _ = nix::unistd::write(tx.as_fd(), &1u64.to_ne_bytes());
    }

    pub(super) fn drain_wakeup(rx: BorrowedFd<'_>) {
        let mut buf = [0u8; 8];
        let _ = nix::unistd::read(rx, &mut buf);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
mod platform {
    use std::io;
    use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
    use std::sync::Arc;

    use nix::sys::socket::{
        AddressFamily, MsgFlags, SockFlag, SockType, send as nix_send, socketpair,
    };

    use super::WakeupPipe;

    pub(super) fn create_wakeup_pipe() -> io::Result<WakeupPipe> {
        // Nonblocking, not just close-on-exec: `wake()` runs on arbitrary
        // publisher threads and a blocking send could park one on a full
        // socket buffer. With O_NONBLOCK a full buffer returns EAGAIN, which
        // `signal_wakeup` swallows -- the pending bytes already make the read
        // end selectable, so the wake is coalesced, not lost.
        let (fd0, fd1) = socketpair(
            AddressFamily::Unix,
            SockType::Stream,
            None,
            SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK,
        )
        .map_err(io::Error::from)?;
        // fd0 = read end (watched by the readiness wait in poll); fd1 = write end (shared by wakers).
        Ok(WakeupPipe {
            rx: fd0,
            tx: Arc::new(fd1),
        })
    }

    pub(super) fn signal_wakeup(tx: &Arc<OwnedFd>) {
        // Write one byte. MSG_NOSIGNAL prevents SIGPIPE if the read end has
        // been dropped (post-adapter-drop waker call). EPIPE is silently
        // swallowed per ADR 0030's drop-semantics contract; EAGAIN (the
        // nonblocking socketpair's buffer is full) is swallowed too -- the
        // bytes already queued make the read end selectable, so the wake the
        // publisher wants is already pending.
        let _ = nix_send(tx.as_raw_fd(), &[1u8], MsgFlags::MSG_NOSIGNAL);
    }

    pub(super) fn drain_wakeup(rx: BorrowedFd<'_>) {
        // Drain any accumulated single-byte wakeup writes. 64 bytes covers 64
        // coalesced wakes before the drain -- sufficient for any real usage.
        let mut buf = [0u8; 64];
        let _ = nix::unistd::read(rx, &mut buf);
    }
}
