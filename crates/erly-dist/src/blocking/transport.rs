use std::io;
use std::net::{Shutdown, TcpStream};
use std::os::unix::io::BorrowedFd;

/// I/O surface abstraction for the blocking distribution driver.
///
/// Implementors provide the raw read/write channel, blocking-mode control, and
/// write-side shutdown. The plaintext adapter uses `std::net::TcpStream`;
/// the TLS adapter uses `rustls::StreamOwned<_, TcpStream>`.
///
/// The driver is generic over `T: BlockingTransport` and is monomorphised
/// at compile time, with no vtable overhead on the hot read/write path.
///
/// # Non-blocking contract
///
/// "Blocking" in the name describes the *caller-facing* API -- `poll` and
/// `send` are synchronous calls on the caller's own thread -- not the socket
/// mode. The socket itself is in **non-blocking mode for the whole
/// post-handshake life of the connection**: the driver parks in `poll(2)`
/// for readiness and then issues reads and writes that never sleep in the
/// kernel. Construction sites call [`set_nonblocking(true)`] exactly once,
/// after the handshake and before the first driver call, and must surface a
/// failure rather than discard it -- every subsequent driver function assumes
/// the mode took.
///
/// This replaced a simulated non-blocking layer: a `getsockopt(SO_SNDTIMEO)`
/// plus two `setsockopt(SO_SNDTIMEO)` calls wrapped every flush, and a
/// `setsockopt(SO_RCVTIMEO)` preceded every post-wait read, to fake with
/// 1 ns / 1 ms deadlines what `O_NONBLOCK` provides for free. The simulation
/// also forced `WouldBlock` and `TimedOut` to be treated alike, which hid a
/// genuine `ETIMEDOUT` (a dead TCP connection) behind "no data yet".
///
/// [`set_nonblocking(true)`]: BlockingTransport::set_nonblocking
pub trait BlockingTransport: io::Read + io::Write {
    /// Put the underlying socket into (`true`) or out of (`false`)
    /// non-blocking mode.
    ///
    /// The driver requires `true` and never toggles the mode itself; see the
    /// trait-level non-blocking contract. `false` exists for the surrender
    /// paths (`DistConnection::into_inner`) that hand the socket back to a
    /// caller who expects the platform default.
    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()>;

    /// Half-close the write side of the connection.
    ///
    /// For TLS transports this should include a `close_notify` alert before
    /// the TCP half-close. Explicit close paths report this result to the
    /// caller (`DistConnection::close` / `TlsDistConnection::close` return
    /// the shutdown error); destructor cleanup is best-effort and discards
    /// it.
    fn shutdown_write(&mut self) -> io::Result<()>;

    /// The underlying socket file descriptor.
    ///
    /// Used by `driver::poll` to pass the socket alongside the wakeup-pipe fd
    /// to the readiness wait. The returned `BorrowedFd` must remain valid for
    /// the duration of the wait; it is not stored beyond it.
    ///
    /// For TLS transports the fd is the underlying TCP socket (the TLS layer
    /// is transparent to the wait; once the TCP socket is readable, the
    /// transport's `read` drives the TLS handshake and decryption internally).
    fn socket_fd(&self) -> BorrowedFd<'_>;
}

impl BlockingTransport for TcpStream {
    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        TcpStream::set_nonblocking(self, nonblocking)
    }

    fn shutdown_write(&mut self) -> io::Result<()> {
        TcpStream::shutdown(self, Shutdown::Write)
    }

    fn socket_fd(&self) -> BorrowedFd<'_> {
        use std::os::unix::io::AsFd;
        self.as_fd()
    }
}
