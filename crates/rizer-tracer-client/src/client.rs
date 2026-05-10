//! `TracerClient<R>`: streaming reader for the OTP `dbg` Op/Size frame format.

use std::io::{self, Read};
use std::net::{TcpStream, ToSocketAddrs};

use crate::error::TracerError;
use rizer_trace_events::TraceEvent;

/// Maximum permitted frame body size. A size field above this value is
/// almost certainly a corrupted header rather than a legitimate trace
/// message; allocating gigabytes blindly is not acceptable.
const MAX_FRAME_BODY: usize = 64 * 1024 * 1024;

/// Streaming reader that yields typed `TraceEvent` values from any `Read`
/// source carrying the `dbg` Op/Size frame format. Sans-io at the type
/// level: the source can be a `TcpStream`, a `Cursor<Vec<u8>>`, a
/// `BufReader<File>`, or any other reader.
pub struct TracerClient<R: Read> {
    reader: R,
    body_buf: Vec<u8>,
    finished: bool,
}

impl<R: Read> TracerClient<R> {
    /// Construct a reader over the given source.
    ///
    /// For high-throughput TCP sources, wrap `reader` in
    /// `std::io::BufReader::new` to coalesce syscalls -- the framing layer
    /// reads 5-byte headers in a tight loop and benefits from a larger
    /// underlying buffer.
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            body_buf: Vec::new(),
            finished: false,
        }
    }

    /// Pull the next event from the stream, blocking on the reader as needed.
    ///
    /// Returns `Ok(None)` on clean EOF at a frame boundary.  Returns
    /// `Err(_)` on framing, decode, or I/O errors.  After any error or
    /// `Ok(None)` the client sets an internal `finished` flag; subsequent
    /// calls return `Ok(None)` immediately.
    pub fn next_event(&mut self) -> Result<Option<TraceEvent>, TracerError> {
        if self.finished {
            return Ok(None);
        }

        // Read the 5-byte header, tracking byte count manually so we can
        // distinguish clean EOF at a frame boundary from a truncated header.
        let mut header = [0u8; 5];
        let n = read_full(&mut self.reader, &mut header)?;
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

        let op = header[0];
        let size = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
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
                let n = read_full(&mut self.reader, body)?;
                if n < size_usize {
                    self.finished = true;
                    return Err(TracerError::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("truncated frame body: declared size {size}, read {n} bytes"),
                    )));
                }

                let term = rizer_etf::decode_with_prefix(&self.body_buf[..size_usize])
                    .map_err(|e| TracerError::Trace(rizer_trace_events::TraceError::Etf(e)))?;
                rizer_trace_events::parse_event(term)
                    .map(Some)
                    .map_err(TracerError::Trace)
            }
            1 => {
                // Op==1: no body; `size` is the drop count.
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

/// Connect to `addr` (typically the IP port from `dbg:trace_port(ip, Port)`)
/// and return a `TracerClient` reading from the resulting `TcpStream`.
pub fn connect<A: ToSocketAddrs>(addr: A) -> Result<TracerClient<TcpStream>, TracerError> {
    let stream = TcpStream::connect(addr)?;
    Ok(TracerClient::new(stream))
}

/// Read bytes into `buf` until the buffer is full or the source signals EOF.
///
/// Returns the number of bytes actually read.  A return value less than
/// `buf.len()` means EOF was reached before the buffer was filled.
/// `Interrupted` errors are retried; all other errors are returned immediately.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize, io::Error> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => return Ok(total),
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}
