use std::io;
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

/// I/O surface abstraction for the blocking distribution driver.
///
/// Implementors provide the raw read/write channel, timeout control, and
/// write-side shutdown. The plaintext adapter uses `std::net::TcpStream`;
/// the TLS adapter uses `rustls::StreamOwned<_, TcpStream>`.
///
/// The driver is generic over `T: BlockingTransport` and is monomorphised
/// at compile time -- no vtable overhead on the hot read/write path.
pub trait BlockingTransport: io::Read + io::Write {
    /// Set the underlying socket's read timeout. `None` clears the timeout.
    fn set_read_timeout(&mut self, t: Option<Duration>) -> io::Result<()>;

    /// Set the underlying socket's write timeout. `None` clears the timeout.
    fn set_write_timeout(&mut self, t: Option<Duration>) -> io::Result<()>;

    /// Return the current write timeout.
    ///
    /// Used by the driver to save and restore the timeout around non-blocking
    /// flush attempts (which temporarily set a 1 ns write timeout).
    fn write_timeout(&self) -> io::Result<Option<Duration>>;

    /// Half-close the write side of the connection.
    ///
    /// Best-effort; callers discard errors. For TLS transports this should
    /// include a `close_notify` alert before the TCP half-close.
    fn shutdown_write(&mut self) -> io::Result<()>;
}

impl BlockingTransport for TcpStream {
    fn set_read_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, t)
    }

    fn set_write_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        TcpStream::set_write_timeout(self, t)
    }

    fn write_timeout(&self) -> io::Result<Option<Duration>> {
        TcpStream::write_timeout(self)
    }

    fn shutdown_write(&mut self) -> io::Result<()> {
        TcpStream::shutdown(self, Shutdown::Write)
    }
}
