//! `PipeWaker`: eventfd / socketpair-based interrupt for
//! [`Adapter::poll`](erly_erldist::Adapter::poll).
//!
//! Implements the waker half of the [`Adapter::waker()`](erly_erldist::Adapter::waker)
//! contract.
//!
//! # Platform strategy
//!
//! - **Linux / Android / FreeBSD** (`cfg(any(target_os = "linux", target_os = "android",
//!   target_os = "freebsd"))`): `eventfd(2)`. Single-descriptor, no read/write
//!   side distinction, no SIGPIPE possible. `write(1u64)` signals; `read()`
//!   drains. Multiple writes before a read coalesce into a single event counter
//!   (level-triggered, as the waker contract requires).
//!
//! - **Other POSIX (macOS, illumos, ...)**: `socketpair(AF_UNIX, SOCK_STREAM)`.
//!   The adapter holds the read end; wakers share the write end via
//!   `Arc<OwnedFd>`. Writing uses `send(2)` with `MSG_NOSIGNAL` so a
//!   post-drop write returns `EPIPE` instead of raising `SIGPIPE`. The error
//!   is silently swallowed.
//!
//! Either way: no panic, no error surface, no SIGPIPE process death.

use std::os::unix::io::{BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use erly_erldist::AdapterWaker;

// ---------------------------------------------------------------------------
// PipeWaker
// ---------------------------------------------------------------------------

/// Write-end handle for the wakeup descriptor held by [`crate::DistConnection`].
///
/// Calling [`wake`](PipeWaker::wake) writes one byte / counter-increment to
/// the underlying eventfd or socketpair, interrupting any `select(2)` that is
/// watching the read end inside `DistConnection::poll`.
///
/// Cheap to clone: the inner `Arc<OwnedFd>` is reference-counted; each clone
/// shares ownership of the same write-end file descriptor.
#[derive(Clone)]
pub struct PipeWaker {
    /// Write end of the wakeup descriptor, shared via Arc.
    ///
    /// On Linux/FreeBSD this is the eventfd itself (single fd; no read/write
    /// distinction -- just a counter). On other POSIX platforms this is the
    /// write end of a `socketpair(AF_UNIX, SOCK_STREAM)` pair.
    pub(crate) tx: Arc<OwnedFd>,
}

impl PipeWaker {
    /// Construct a `PipeWaker` from an `Arc<OwnedFd>` write-end reference.
    ///
    /// Used by adapter crates that hold the write end themselves
    /// (e.g. `erly-erldist-tls-blocking`).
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
    /// Read end -- held by the adapter, watched by `select(2)` inside `poll`.
    pub rx: OwnedFd,
    /// Write end -- given to wakers via `Arc`.
    pub tx: Arc<OwnedFd>,
}

impl WakeupPipe {
    /// Create a new wakeup descriptor pair.
    ///
    /// Prefers `eventfd(2)` on Linux/Android/FreeBSD; falls back to
    /// `socketpair(AF_UNIX, SOCK_STREAM)` on other POSIX targets. Panics
    /// only if the OS refuses to allocate the file descriptor (fd exhaustion).
    pub fn new() -> Self {
        platform::create_wakeup_pipe()
    }
}

impl Default for WakeupPipe {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Drain helper used inside DistConnection::poll
// ---------------------------------------------------------------------------

/// Drain the wakeup fd after `select(2)` signals it is readable.
///
/// For eventfd: reads and discards the u64 counter.
/// For socketpair: reads and discards up to 64 bytes (any accumulated single-
/// byte writes since the last drain).
///
/// Ignores errors: a drain failure on a wakeup-only fd is not fatal; it just
/// means the next `select` will return immediately again with the fd still set.
pub fn drain_wakeup(rx: BorrowedFd<'_>) {
    platform::drain_wakeup(rx);
}

// ---------------------------------------------------------------------------
// Platform-specific implementations
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
mod platform {
    use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};
    use std::sync::Arc;

    use nix::sys::eventfd::{EfdFlags, EventFd};

    use super::WakeupPipe;

    pub(super) fn create_wakeup_pipe() -> WakeupPipe {
        let efd = EventFd::from_flags(EfdFlags::EFD_CLOEXEC)
            .expect("eventfd allocation failed (fd exhaustion?)");
        // EventFd is both read and write side -- there is only one fd.
        // We keep the OwnedFd in rx and share a clone (via Arc) in tx.
        let owned: OwnedFd = efd.into();
        let tx_fd = owned
            .try_clone()
            .expect("eventfd dup failed (fd exhaustion?)");
        WakeupPipe {
            rx: owned,
            tx: Arc::new(tx_fd),
        }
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
    use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
    use std::sync::Arc;

    use nix::sys::socket::{
        AddressFamily, MsgFlags, SockFlag, SockType, send as nix_send, socketpair,
    };

    use super::WakeupPipe;

    pub(super) fn create_wakeup_pipe() -> WakeupPipe {
        let (fd0, fd1) = socketpair(
            AddressFamily::Unix,
            SockType::Stream,
            None,
            SockFlag::SOCK_CLOEXEC,
        )
        .expect("socketpair allocation failed (fd exhaustion?)");
        // fd0 = read end (watched by select in poll); fd1 = write end (shared by wakers).
        WakeupPipe {
            rx: fd0,
            tx: Arc::new(fd1),
        }
    }

    pub(super) fn signal_wakeup(tx: &Arc<OwnedFd>) {
        // Write one byte. MSG_NOSIGNAL prevents SIGPIPE if the read end has
        // been dropped (post-adapter-drop waker call). EPIPE is silently
        // swallowed per ADR 0030's drop-semantics contract.
        let _ = nix_send(tx.as_raw_fd(), &[1u8], MsgFlags::MSG_NOSIGNAL);
    }

    pub(super) fn drain_wakeup(rx: BorrowedFd<'_>) {
        // Drain any accumulated single-byte wakeup writes. 64 bytes covers 64
        // coalesced wakes before the drain -- sufficient for any real usage.
        let mut buf = [0u8; 64];
        let _ = nix::unistd::read(rx, &mut buf);
    }
}

// ---------------------------------------------------------------------------
// select(2) helpers used in DistConnection::poll
// ---------------------------------------------------------------------------

/// Build a `nix` `TimeVal` from a [`Duration`].
///
/// Clamps to zero if the duration would be negative (impossible with
/// `std::time::Duration` but explicit for clarity). Uses microseconds for
/// sub-second precision.
pub fn duration_to_timeval(d: Duration) -> nix::sys::time::TimeVal {
    use nix::sys::time::TimeValLike;
    let us = d.as_micros().min(i64::MAX as u128) as i64;
    nix::sys::time::TimeVal::microseconds(us)
}

// Re-export the select primitives used by DistConnection::poll so it has a
// single import path.
pub use nix::sys::select::FdSet;
pub use nix::sys::select::select;
