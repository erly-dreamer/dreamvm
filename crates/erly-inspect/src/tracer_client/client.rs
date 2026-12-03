//! `TracerClient<R>`: streaming reader for the OTP `dbg` Op/Size frame format.

use std::io::{self, Read};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::deps::erly_trace_events::TraceEvent;
use crate::tracer_client::error::TracerError;

/// Maximum permitted frame body size. A size field above this value is
/// almost certainly a corrupted header rather than a legitimate trace
/// message; allocating gigabytes blindly is not acceptable.
const MAX_FRAME_BODY: usize = 64 * 1024 * 1024;

/// Streaming reader that yields typed `TraceEvent` values from any `Read`
/// source carrying the `dbg` Op/Size frame format. The source can be a
/// `TcpStream`, a `Cursor<Vec<u8>>`, a `BufReader<File>`, or any other
/// reader; `next_event` blocks on the source's `read` call.
pub struct TracerClient<R: Read> {
    reader: R,
    header: [u8; 5],
    header_read: usize,
    body_buf: Vec<u8>,
    body_read: usize,
    finished: bool,
}

impl<R: Read> TracerClient<R> {
    /// Construct a reader over the given source.
    ///
    /// For high-throughput TCP sources, wrap `reader` in
    /// `std::io::BufReader::new` to coalesce syscalls. The framing layer
    /// reads 5-byte headers in a tight loop and benefits from a larger
    /// underlying buffer.
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            header: [0; 5],
            header_read: 0,
            body_buf: Vec::new(),
            body_read: 0,
            finished: false,
        }
    }

    /// Borrow the underlying reader.
    ///
    /// This is useful for inspecting reader-specific configuration such as
    /// a TCP stream's current read timeout.
    pub fn get_ref(&self) -> &R {
        &self.reader
    }

    /// Mutably borrow the underlying reader.
    ///
    /// This is useful for updating reader-specific configuration such as a
    /// TCP stream's read timeout between event pulls.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Consume the client and return the underlying reader.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// Pull the next event from the stream, blocking on the reader as needed.
    ///
    /// Returns `Ok(None)` on clean EOF at a frame boundary.  Returns
    /// `Err(_)` on framing, decode, or I/O errors.  After any error or
    /// `Ok(None)` the client sets an internal `finished` flag; subsequent
    /// calls return `Ok(None)` immediately.
    pub fn next_event(&mut self) -> Result<Option<TraceEvent>, TracerError> {
        let result = self.next_event_resumable();
        if result.is_err() {
            self.finished = true;
        }
        result
    }

    /// Pull the next event, retaining partial frames across read timeouts.
    ///
    /// Like [`Self::next_event`], this blocks on the reader and returns
    /// `Ok(None)` on clean EOF. An I/O error of kind `WouldBlock` or
    /// `TimedOut` preserves the bytes already read; call again to resume
    /// the same frame. All other errors finish the client.
    pub fn next_event_resumable(&mut self) -> Result<Option<TraceEvent>, TracerError> {
        if self.finished {
            return Ok(None);
        }

        // Read the 5-byte header, tracking byte count manually so we can
        // distinguish clean EOF at a frame boundary from a truncated header.
        let n = match read_full(&mut self.reader, &mut self.header, &mut self.header_read) {
            Ok(n) => n,
            Err(e) => {
                self.finished = !is_idle_timeout(&e);
                return Err(TracerError::Io(e));
            }
        };
        if n == 0 {
            // Clean EOF exactly at a frame boundary.
            self.finished = true;
            return Ok(None);
        }
        if n < 5 {
            // Partial header: stream is broken.
            self.finished = true;
            return Err(TracerError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("truncated frame header: read {n} of 5 bytes"),
            )));
        }

        let op = self.header[0];
        let size = u32::from_be_bytes([
            self.header[1],
            self.header[2],
            self.header[3],
            self.header[4],
        ]);
        let size_usize = size as usize;

        match op {
            0 => {
                // Op==0: `size` bytes of ETF body follow.
                if size_usize > MAX_FRAME_BODY {
                    self.finished = true;
                    return Err(TracerError::OversizedFrame { size });
                }

                // Reuse the body buffer across calls to avoid repeated
                // allocation. The buffer grows to the largest body seen and
                // never shrinks; the `MAX_FRAME_BODY` cap is the adversarial
                // defense, not the buffer-shrink policy.
                if self.body_buf.len() < size_usize {
                    self.body_buf.resize(size_usize, 0);
                }

                let body = &mut self.body_buf[..size_usize];
                let n = match read_full(&mut self.reader, body, &mut self.body_read) {
                    Ok(n) => n,
                    Err(e) => {
                        self.finished = !is_idle_timeout(&e);
                        return Err(TracerError::Io(e));
                    }
                };
                if n < size_usize {
                    self.finished = true;
                    return Err(TracerError::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("truncated frame body: declared size {size}, read {n} bytes"),
                    )));
                }

                self.header_read = 0;
                self.body_read = 0;
                match crate::deps::erly_trace_events::decode_event(&self.body_buf[..size_usize]) {
                    Ok(event) => Ok(Some(event)),
                    Err(e) => {
                        self.finished = true;
                        Err(TracerError::Trace(e))
                    }
                }
            }
            1 => {
                // Op==1: no body; `size` is the drop count.
                self.header_read = 0;
                Ok(Some(TraceEvent::Drop(size)))
            }
            op => {
                // Op>=2: unknown, no resync possible.
                self.finished = true;
                Err(TracerError::UnknownFrameOp { op })
            }
        }
    }
}

impl<R: Read> Iterator for TracerClient<R> {
    type Item = Result<TraceEvent, TracerError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        match self.next_event() {
            Ok(Some(event)) => Some(Ok(event)),
            Ok(None) => {
                self.finished = true;
                None
            }
            Err(e) => {
                self.finished = true;
                Some(Err(e))
            }
        }
    }
}

/// Builder for `TracerClient<TcpStream>` that exposes per-operation timeout
/// configuration.
///
/// Obtain via [`TracerClient::builder`].
///
/// ```no_run
/// use std::time::Duration;
/// use erly_inspect::tracer_client::TracerClientBuilder;
///
/// let mut client = TracerClientBuilder::new()
///     .connect_timeout(Duration::from_secs(5))
///     .read_timeout(Duration::from_secs(1))
///     .connect("127.0.0.1:4711")
///     .unwrap();
/// for event in &mut client {
///     println!("{:?}", event.unwrap());
/// }
/// ```
#[derive(Debug, Default)]
pub struct TracerClientBuilder {
    /// Timeout applied to the initial TCP connection attempt.
    ///
    /// `None` = OS default (can be arbitrarily long on some platforms).
    connect_timeout: Option<Duration>,
    /// Timeout applied to each individual `read` call on the connected stream.
    ///
    /// `None` = OS default (no read deadline).
    ///
    /// Note: this timeout fires *per read call*, not per event.  A slow trickle
    /// of bytes can keep a session alive past the configured duration as long as
    /// each individual `read` returns within it.
    read_timeout: Option<Duration>,
}

impl TracerClientBuilder {
    /// Create a builder with all options at their defaults (no timeouts).
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the TCP connect timeout.
    ///
    /// When `Some(dur)`, each address returned by [`ToSocketAddrs`] is tried
    /// in order with [`TcpStream::connect_timeout`], and `dur` is the *total*
    /// budget across all attempts: each address gets whatever remains of it,
    /// so N unresponsive addresses cannot consume N times the configured
    /// bound. The connection attempt fails with [`TracerError::Io`] after the
    /// budget is exhausted or every address failed. `None` (the default)
    /// falls back to [`TcpStream::connect`] and the OS-level timeout.
    pub fn connect_timeout(mut self, dur: Duration) -> Self {
        self.connect_timeout = Some(dur);
        self
    }

    /// Set the per-read timeout on the connected stream.
    ///
    /// When `Some(dur)`, [`TcpStream::set_read_timeout`]`(Some(dur))` is
    /// called immediately after the connection is established.  If any single
    /// `read` call blocks longer than `dur`, it returns an [`TracerError::Io`]
    /// with kind `WouldBlock` (Unix) or `TimedOut` (Windows).  `None` (the
    /// default) leaves the OS default (blocking indefinitely).
    ///
    /// Note: this timeout fires *per read call*, not per event.  A slow trickle
    /// of bytes can keep a session alive past the configured duration as long as
    /// each individual `read` returns within it.
    pub fn read_timeout(mut self, dur: Duration) -> Self {
        self.read_timeout = Some(dur);
        self
    }

    /// Connect to `addr` and return a [`TracerClient`] with the configured
    /// timeouts applied.
    ///
    /// Fails with [`TracerError::Io`] if the connection cannot be
    /// established. When `connect_timeout` is set, it bounds the whole
    /// connect phase across every resolved address (each attempt gets the
    /// remaining budget), not per address.
    pub fn connect<A: ToSocketAddrs>(
        self,
        addr: A,
    ) -> Result<TracerClient<TcpStream>, TracerError> {
        let stream = match self.connect_timeout {
            None => TcpStream::connect(addr)?,
            Some(dur) => connect_with_timeout(addr, dur)?,
        };
        if let Some(dur) = self.read_timeout {
            stream.set_read_timeout(Some(dur))?;
        }
        Ok(TracerClient::new(stream))
    }
}

/// Connect to `addr`, trying every resolved address under one shared
/// `timeout` budget: the first attempt gets the full budget, and each
/// later attempt gets whatever remains, so a peer resolving to several
/// unresponsive addresses cannot consume multiples of the configured
/// bound.
pub(crate) fn connect_with_timeout<A: ToSocketAddrs>(
    addr: A,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let deadline = std::time::Instant::now() + timeout;
    let mut last_error = None;
    for addr in addr.to_socket_addrs()? {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }

    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no addresses to connect")))
}

impl TracerClient<TcpStream> {
    /// Return a builder for constructing a `TracerClient<TcpStream>` with
    /// custom timeout options.
    pub fn builder() -> TracerClientBuilder {
        TracerClientBuilder::new()
    }
}

/// Connect to `addr` (typically the IP port from `dbg:trace_port(ip, Port)`)
/// and return a `TracerClient` reading from the resulting `TcpStream`.
///
/// This is a thin convenience wrapper over
/// `TracerClient::builder().connect(addr)`. For connect or read timeout
/// control use the builder directly.
pub fn connect<A: ToSocketAddrs>(addr: A) -> Result<TracerClient<TcpStream>, TracerError> {
    TracerClientBuilder::new().connect(addr)
}

/// Read bytes into `buf` until the buffer is full or the source signals EOF.
///
/// Returns the number of bytes actually read.  A return value less than
/// `buf.len()` means EOF was reached before the buffer was filled.
/// `total` retains progress when an error interrupts the read.
/// `Interrupted` errors are retried; all other errors are returned immediately.
fn read_full(r: &mut impl Read, buf: &mut [u8], total: &mut usize) -> Result<usize, io::Error> {
    while *total < buf.len() {
        match r.read(&mut buf[*total..]) {
            Ok(0) => return Ok(*total),
            Ok(n) => *total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(*total)
}

/// Whether an I/O error represents an idle read timeout.
///
/// Socket read timeouts use `WouldBlock` on some platforms and `TimedOut`
/// on others. Neither kind means the trace transport has closed.
pub fn is_idle_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}
