//! In-VM `trace_ip_drv`, the `runtime_tools` trace port behind
//! `dbg:trace_port(ip, Port)`.
//!
//! The driver (`lib/runtime_tools/c_src/trace_ip_drv.c`) listens on a TCP port
//! and forwards each trace message the VM writes to it to one connected
//! client as a frame `<<Op:8, Size:32, Term/binary>>`: `Op` 0 carries a
//! term in external format, and `Op` 1 reports that `Size` messages were
//! dropped because the bounded queue was full. A client that is not yet
//! connected either misses messages or, with the `fill always` flag, finds
//! them queued on connect.
//!
//! Start arguments are `"trace_ip_drv <Port> <QueueSize> <Flags>"` (parsed
//! like `sscanf`). `Flags` bit 1 selects drop-oldest, which the C driver
//! defines but never reads, and bit 2 fills the queue when nobody is
//! listening. `port_control(Port, $p, [])` answers `<<0, ListenPort:16>>`.
//!
//! The queue is a ring of `QueueSize + 1` slots with the C driver's exact
//! overflow rule: when two slots remain a drop frame replaces the next
//! message, and further messages only raise its count.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use dreamvm_core_actor::io_port_driver::{PortDriver, SyncWriteOutcome};

const FLAG_FILL_ALWAYS: u32 = 2;
const FLAG_LISTEN_PORT: u32 = 4;
const OP_BINARY: u8 = 0;
const OP_DROP: u8 = 1;
/// The driver's `trace_ip_control` command byte for "get listen port" (`$p`).
const CONTROL_LISTEN_PORT: u32 = b'p' as u32;
const POLL_INTERVAL: Duration = Duration::from_millis(2);
/// Upper bound on caller-supplied queue slot count (`QueueSize`).
/// Prevents multi-gigabyte eager allocations before binding or committing global state.
const MAX_QUEUE_SIZE: usize = 1 << 20;
const FRAME_HEADER_LEN: usize = 5;

/// Validates that `data_len` fits in the 32-bit `trace_ip_drv` frame header
/// and that the total `5 + data_len` frame size does not overflow `usize`.
fn checked_frame_len(data_len: usize) -> Option<(u32, usize)> {
    let wire_len = u32::try_from(data_len).ok()?;
    let total_len = FRAME_HEADER_LEN.checked_add(data_len)?;
    Some((wire_len, total_len))
}

/// Allocates the bounded ring storage fallibly before binding a socket or
/// reserving a process-wide port entry.
fn allocate_queue(queue_size: i32) -> Result<Vec<Option<Message>>, TraceIpStartError> {
    let queue_size = usize::try_from(queue_size).map_err(|_| TraceIpStartError)?;
    if queue_size > MAX_QUEUE_SIZE {
        return Err(TraceIpStartError);
    }
    let capacity = queue_size.checked_add(1).ok_or(TraceIpStartError)?;
    let mut queue = Vec::new();
    queue
        .try_reserve_exact(capacity)
        .map_err(|_| TraceIpStartError)?;
    queue.resize_with(capacity, || None);
    Ok(queue)
}

/// Listen ports of every open `trace_ip_drv` port; a second open of the same port fails.
fn ports_in_use() -> &'static Mutex<HashSet<u16>> {
    static PORTS: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
    PORTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes of `buf` written to `client` before the socket would block, or `None` on error.
fn write_until_blocked(client: &mut impl Write, buf: &[u8]) -> Option<usize> {
    let mut sent = 0;
    while sent < buf.len() {
        match client.write(&buf[sent..]) {
            Ok(0) => return None,
            Ok(n) => sent += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(sent)
}

/// One queued frame: the five header bytes then the term, and how much has been sent.
struct Message {
    bin: Vec<u8>,
    written: usize,
}

impl Message {
    fn try_new(data_len: usize, op: u8, number: u32) -> Option<Self> {
        let total_len = FRAME_HEADER_LEN.checked_add(data_len)?;
        let mut bin = Vec::new();
        bin.try_reserve_exact(total_len).ok()?;
        bin.resize(total_len, 0);
        bin[0] = op;
        bin[1..FRAME_HEADER_LEN].copy_from_slice(&number.to_be_bytes());
        Some(Self { bin, written: 0 })
    }
}

struct Inner {
    flags: u32,
    /// Ring capacity, `QueueSize + 1`.
    capacity: usize,
    queue: Vec<Option<Message>>,
    start: usize,
    stop: usize,
    /// A frame whose first bytes went straight to the client before the socket
    /// would block. Its suffix is sent before any queued frame, and no ring
    /// overflow can replace it: a frame the client has begun to receive is fixed.
    in_progress: Option<Message>,
    listener: Option<TcpListener>,
    client: Option<TcpStream>,
    closed: bool,
}

impl Inner {
    fn wrap(&self, index: usize) -> usize {
        if index == self.capacity { 0 } else { index }
    }

    /// Whether a frame, partly sent or queued, waits for the client.
    fn has_backlog(&self) -> bool {
        self.in_progress.is_some() || self.queue[self.start].is_some()
    }

    /// `enque_message` in `trace_ip_drv.c`.
    /// Returns `false` if `data` exceeds the 32-bit frame length limit or
    /// frame buffer allocation fails.
    fn enqueue(&mut self, data: &[u8]) -> bool {
        let Some((wire_len, _)) = checked_frame_len(data.len()) else {
            return false;
        };
        let diff = self.stop as isize - self.start as isize;
        let cap = self.capacity as isize;
        if diff == -1 || diff == cap - 1 {
            // The count is the frame's 32-bit field; `put_be32(get_be(..) + 1, ..)` in
            // the C driver wraps it at `2^32` drops, and so does this. Only a drop frame
            // no byte of which has been sent can count: a frame the client has begun to
            // receive is fixed, so with a one-slot ring, where the newest slot is also
            // the one being sent, the message is dropped uncounted instead. A frame
            // begun by a direct write is held apart in `in_progress`, outside the ring.
            if let Some(top) = self.queue[self.stop].as_mut()
                && top.bin[0] == OP_DROP
                && top.written == 0
            {
                let count = u32::from_be_bytes([top.bin[1], top.bin[2], top.bin[3], top.bin[4]]);
                top.bin[1..5].copy_from_slice(&count.wrapping_add(1).to_be_bytes());
            }
        } else if diff == -2 || diff == cap - 2 {
            let Some(drop_msg) = Message::try_new(0, OP_DROP, 1) else {
                return false;
            };
            self.stop = self.wrap(self.stop + 1);
            self.queue[self.stop] = Some(drop_msg);
        } else {
            let Some(mut message) = Message::try_new(data.len(), OP_BINARY, wire_len) else {
                return false;
            };
            message.bin[FRAME_HEADER_LEN..].copy_from_slice(data);
            if self.queue[self.stop].is_some() {
                self.stop = self.wrap(self.stop + 1);
            }
            self.queue[self.stop] = Some(message);
        }
        true
    }

    /// Keeps the unsent suffix of a frame `written` bytes of which the client has
    /// already received. Only the client's own end can end such a frame, so a suffix
    /// that cannot be kept closes the client rather than leave a torn frame on the
    /// wire. Returns `false` if the suffix could not be kept.
    fn keep_suffix(&mut self, data: &[u8], written: usize) -> bool {
        let frame = checked_frame_len(data.len())
            .and_then(|(wire_len, _)| Message::try_new(data.len(), OP_BINARY, wire_len));
        let Some(mut frame) = frame else {
            self.close_client();
            return false;
        };
        frame.bin[FRAME_HEADER_LEN..].copy_from_slice(data);
        frame.written = written;
        self.in_progress = Some(frame);
        true
    }

    fn clean_queue(&mut self) {
        self.queue.iter_mut().for_each(|slot| *slot = None);
        self.start = 0;
        self.stop = 0;
    }

    /// `close_client`: back to listening; unless filling always, the queue is dropped.
    fn close_client(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = client.shutdown(Shutdown::Both);
        }
        self.flags |= FLAG_LISTEN_PORT;
        // The next client starts at a frame boundary.
        self.in_progress = None;
        if self.flags & FLAG_FILL_ALWAYS == 0 {
            self.clean_queue();
        } else if let Some(head) = self.queue[self.start].as_mut() {
            head.written = 0;
        }
    }

    /// `write_until_done`: bytes sent before the socket would block, or `None` on error.
    fn write_until_done(&mut self, buf: &[u8]) -> Option<usize> {
        write_until_blocked(self.client.as_mut()?, buf)
    }

    /// `trace_ip_ready_output`: send queued frames until the socket would block.
    fn flush(&mut self) {
        if let Some(mut frame) = self.in_progress.take() {
            let sent = match self.client.as_mut() {
                Some(client) => write_until_blocked(client, &frame.bin[frame.written..]),
                None => None,
            };
            let Some(sent) = sent else {
                self.close_client();
                return;
            };
            frame.written += sent;
            if frame.written < frame.bin.len() {
                self.in_progress = Some(frame);
                return;
            }
        }
        loop {
            // The suffix is written straight from the queued frame, whose cursor
            // moves by what the socket took.
            let sent = match (self.queue[self.start].as_mut(), self.client.as_mut()) {
                (None, _) => return,
                (Some(message), Some(client)) => {
                    write_until_blocked(client, &message.bin[message.written..]).map(|sent| {
                        message.written += sent;
                        message.written == message.bin.len()
                    })
                }
                (Some(_), None) => None,
            };
            match sent {
                None => {
                    self.close_client();
                    return;
                }
                Some(false) => return,
                Some(true) => {}
            }
            self.queue[self.start] = None;
            if self.start == self.stop {
                return;
            }
            self.start = self.wrap(self.start + 1);
        }
    }

    /// `trywrite`: the header, then the term; the bytes sent, or `None` after closing the client.
    fn try_write(&mut self, data: &[u8]) -> Option<usize> {
        let (wire_len, _) = checked_frame_len(data.len())?;
        let mut header = [0u8; FRAME_HEADER_LEN];
        header[0] = OP_BINARY;
        header[1..FRAME_HEADER_LEN].copy_from_slice(&wire_len.to_be_bytes());
        let Some(sent) = self.write_until_done(&header) else {
            self.close_client();
            return None;
        };
        if sent < FRAME_HEADER_LEN {
            return Some(sent);
        }
        let Some(body) = self.write_until_done(data) else {
            self.close_client();
            return None;
        };
        body.checked_add(FRAME_HEADER_LEN)
    }

    /// `trace_ip_output`: one message written by the VM.
    /// Returns `false` if the frame exceeds the 32-bit wire length limit or
    /// queue buffer reservation fails.
    fn output(&mut self, data: &[u8]) -> bool {
        let Some((_, total_len)) = checked_frame_len(data.len()) else {
            return false;
        };
        if self.flags & FLAG_LISTEN_PORT != 0 {
            if self.flags & FLAG_FILL_ALWAYS != 0 {
                return self.enqueue(data);
            }
            return true;
        }
        if self.has_backlog() {
            self.flush();
        }
        if !self.has_backlog() {
            if let Some(written) = self.try_write(data)
                && written < total_len
            {
                return self.keep_suffix(data, written);
            }
            return true;
        }
        self.enqueue(data)
    }
}

struct Shared {
    inner: Mutex<Inner>,
    stop_cv: Condvar,
    listen_port: u16,
    stopped: AtomicBool,
    port_released: AtomicBool,
}

impl Shared {
    fn release_port_once(&self) {
        if !self.port_released.swap(true, Ordering::AcqRel) {
            lock(ports_in_use()).remove(&self.listen_port);
        }
    }
}

/// The `trace_ip_drv` driver instance behind one port.
///
/// Dropping the driver shuts down its listener, releases its port reservation,
/// and joins its background worker thread so failed port registration cannot
/// leak worker custody.
pub struct TraceIpDriver {
    shared: Arc<Shared>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// Why `trace_ip_drv` refused to start (`ERL_DRV_ERROR_GENERAL`, `einval` to the caller).
#[derive(Debug)]
pub struct TraceIpStartError;

/// `sscanf("%d %d %d")` over the arguments after the driver name.
fn scan_start_args(command: &str) -> Option<(i32, i32, i32)> {
    let rest = command.strip_prefix("trace_ip_drv")?;
    let mut numbers = [0i32; 3];
    let mut cursor = rest;
    for slot in &mut numbers {
        let trimmed = cursor.trim_start();
        let end = trimmed
            .char_indices()
            .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
            .map_or(trimmed.len(), |(i, _)| i);
        *slot = trimmed[..end].parse().ok()?;
        cursor = &trimmed[end..];
    }
    Some((numbers[0], numbers[1], numbers[2]))
}

impl TraceIpDriver {
    /// Starts the driver for the open-port command `command`
    /// (`"trace_ip_drv <Port> <QueueSize> <Flags>"`).
    ///
    /// # Errors
    /// Returns [`TraceIpStartError`] for malformed arguments, a flag value above 3, a
    /// negative port or queue size, a queue size above `MAX_QUEUE_SIZE` (`1,048,576`)
    /// or that cannot be reserved, a listen port another `trace_ip_drv` port holds, or
    /// when the TCP listener cannot be bound.
    pub fn start(command: &str) -> Result<Self, TraceIpStartError> {
        let (port_number, queue_size, flags) = scan_start_args(command).ok_or(TraceIpStartError)?;
        if !(0..=3).contains(&flags) || port_number < 0 || queue_size < 0 {
            return Err(TraceIpStartError);
        }
        let port_number = u16::try_from(port_number).map_err(|_| TraceIpStartError)?;
        let queue = allocate_queue(queue_size)?;
        let capacity = queue.len();
        if port_number != 0 && lock(ports_in_use()).contains(&port_number) {
            return Err(TraceIpStartError);
        }
        let listener = bind_listener(port_number).map_err(|_| TraceIpStartError)?;
        listener
            .set_nonblocking(true)
            .map_err(|_| TraceIpStartError)?;
        let listen_port = listener.local_addr().map_err(|_| TraceIpStartError)?.port();
        if !lock(ports_in_use()).insert(listen_port) {
            return Err(TraceIpStartError);
        }
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                flags: flags as u32 | FLAG_LISTEN_PORT,
                capacity,
                queue,
                start: 0,
                stop: 0,
                in_progress: None,
                listener: Some(listener),
                client: None,
                closed: false,
            }),
            stop_cv: Condvar::new(),
            listen_port,
            stopped: AtomicBool::new(false),
            port_released: AtomicBool::new(false),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("trace_ip_drv".to_owned())
            .spawn(move || serve(&worker_shared))
            .map_err(|_| {
                shared.release_port_once();
                TraceIpStartError
            })?;
        Ok(Self {
            shared,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// The TCP port the driver listens on.
    #[must_use]
    pub fn listen_port(&self) -> u16 {
        self.shared.listen_port
    }

    fn shutdown(&self) {
        {
            let mut inner = lock(&self.shared.inner);
            inner.closed = true;
            inner.flags = 0;
            inner.listener.take();
            if let Some(client) = inner.client.take() {
                let _ = client.shutdown(Shutdown::Both);
            }
            inner.clean_queue();
            inner.in_progress = None;
        }
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.stop_cv.notify_all();
        let handle = lock(&self.worker).take();
        if let Some(handle) = handle
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
        self.shared.release_port_once();
    }
}

impl Drop for TraceIpDriver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn bind_listener(port: u16) -> std::io::Result<TcpListener> {
    // The C driver sets `SO_REUSEADDR`; `std` does so for listeners on Unix.
    TcpListener::bind(("0.0.0.0", port))
}

/// Accepts the one client (extra connections are accepted and dropped), flushes the
/// queue as the socket drains, and notices the client closing.
fn serve(shared: &Shared) {
    let mut scratch = [0u8; 128];
    while !shared.stopped.load(Ordering::Acquire) {
        let mut inner = lock(&shared.inner);
        if inner.closed {
            break;
        }
        if let Some(listener) = inner.listener.as_ref()
            && let Ok((stream, _)) = listener.accept()
        {
            if inner.client.is_some() {
                drop(stream);
            } else if stream.set_nonblocking(true).is_ok() {
                inner.client = Some(stream);
                inner.flags &= !FLAG_LISTEN_PORT;
                if inner.has_backlog() {
                    inner.flush();
                }
            }
        }
        if inner.client.is_some() {
            if inner.has_backlog() {
                inner.flush();
            }
            let closed = match inner.client.as_mut().map(|c| c.read(&mut scratch)) {
                Some(Ok(0)) => true,
                Some(Err(e))
                    if !matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    false
                }
                _ => false,
            };
            if closed {
                inner.close_client();
            }
        }
        let (inner, _) = shared
            .stop_cv
            .wait_timeout_while(inner, POLL_INTERVAL, |i| !i.closed)
            .unwrap_or_else(PoisonError::into_inner);
        if inner.closed {
            break;
        }
    }
    lock(&shared.inner).listener.take();
    shared.release_port_once();
}

impl PortDriver for TraceIpDriver {
    fn driver_name(&self) -> &'static str {
        "trace_ip_drv"
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        let mut inner = lock(&self.shared.inner);
        if inner.closed {
            return SyncWriteOutcome::Closed(0);
        }
        inner.output(data);
        SyncWriteOutcome::Completed
    }

    fn control(&self, command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        if command == CONTROL_LISTEN_PORT {
            let port = self.shared.listen_port.to_be_bytes();
            Ok(vec![0, port[0], port[1]])
        } else {
            Err(1)
        }
    }

    fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(1)
    }

    fn control_returns_binary(&self) -> bool {
        true
    }

    fn close(&self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_arguments_scan_like_sscanf() {
        assert_eq!(
            scan_start_args("trace_ip_drv 4711 200 2"),
            Some((4711, 200, 2))
        );
        assert_eq!(
            scan_start_args("trace_ip_drv   0 10 0 trailing"),
            Some((0, 10, 0))
        );
        assert_eq!(scan_start_args("trace_ip_drv -1 5 1"), Some((-1, 5, 1)));
        assert_eq!(scan_start_args("trace_ip_drv 1 2"), None);
        assert_eq!(scan_start_args("trace_ip_drv x y z"), None);
        assert_eq!(scan_start_args("other 1 2 3"), None);
    }

    #[test]
    fn invalid_arguments_and_duplicate_ports_do_not_start() {
        assert!(TraceIpDriver::start("trace_ip_drv 0 10 9").is_err());
        assert!(TraceIpDriver::start("trace_ip_drv 0 -1 0").is_err());
        assert!(TraceIpDriver::start("trace_ip_drv -5 1 0").is_err());
        assert!(TraceIpDriver::start("trace_ip_drv").is_err());
        let first = TraceIpDriver::start("trace_ip_drv 0 4 2").expect("start");
        let again = format!("trace_ip_drv {} 4 2", first.listen_port());
        assert!(TraceIpDriver::start(&again).is_err());
        first.close();
    }

    #[test]
    fn dropping_unpublished_driver_rolls_back_worker_and_port_reservation() {
        let driver = TraceIpDriver::start("trace_ip_drv 0 4 2").expect("start");
        let port = driver.listen_port();
        let cmd = format!("trace_ip_drv {port} 4 2");
        assert!(TraceIpDriver::start(&cmd).is_err());

        // Drop without calling `close()`, as happens when port table registration fails.
        drop(driver);

        // Worker has stopped, listener is closed, and port reservation is free immediately.
        let restarted = TraceIpDriver::start(&cmd).expect("rebind after drop rollback");
        assert_eq!(restarted.listen_port(), port);
        drop(restarted);
    }

    #[test]
    fn failed_port_table_registration_rolls_back_trace_ip_driver() {
        use crate::port::core_port_host::CorePortAtoms;
        use dreamvm_core_actor::io_port_driver::{
            DirectoryIoTrapHost, PortConfig, PortDriverKind, PortError, PortTable,
        };
        use dreamvm_core_actor::kernel::PidSlotDirectory;
        use dreamvm_core_word::{AtomTable, RawWord};

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let port_atoms = CorePortAtoms::new(&atoms);
        // Passing a non-PID owner forces `open_port` to fail before publishing the driver.
        let table = PortTable::new(1, 1024, port_atoms.noproc, port_atoms.closed);
        let host = DirectoryIoTrapHost::new(dir, port_atoms.as_port_atom_ids());
        let driver = TraceIpDriver::start("trace_ip_drv 0 4 2").expect("start");
        let port = driver.listen_port();
        let cmd = format!("trace_ip_drv {port} 4 2");

        let err = table
            .open_port(
                0,
                RawWord::small(1),
                PortDriverKind::Custom(Box::new(driver)),
                PortConfig::default(),
                &host,
            )
            .unwrap_err();
        assert_eq!(err, PortError::BadArg);

        // Dropping the rejected driver inside `open_port` must have rolled back the worker.
        let restarted = TraceIpDriver::start(&cmd).expect("rebind after failed open_port");
        assert_eq!(restarted.listen_port(), port);
        drop(restarted);
    }

    #[test]
    fn queue_overflow_collapses_into_a_drop_frame() {
        let mut inner = Inner {
            flags: FLAG_FILL_ALWAYS | FLAG_LISTEN_PORT,
            capacity: 4,
            queue: (0..4).map(|_| None).collect(),
            start: 0,
            stop: 0,
            in_progress: None,
            listener: None,
            client: None,
            closed: false,
        };
        for n in 0..10u8 {
            inner.output(&[n]);
        }
        let frames: Vec<Vec<u8>> = inner
            .queue
            .iter()
            .flatten()
            .map(|m| m.bin.clone())
            .collect();
        // Ring of 4: three real messages, then a drop frame counting the other seven.
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0], vec![0, 0, 0, 0, 1, 0]);
        assert_eq!(frames[1], vec![0, 0, 0, 0, 1, 1]);
        assert_eq!(frames[2], vec![0, 0, 0, 0, 1, 2]);
        assert_eq!(frames[3], vec![1, 0, 0, 0, 7]);
    }

    #[test]
    fn frame_length_bounds_reject_overflow_and_over_u32() {
        assert_eq!(checked_frame_len(0), Some((0, FRAME_HEADER_LEN)));
        assert_eq!(checked_frame_len(128), Some((128, 128 + FRAME_HEADER_LEN)));
        assert_eq!(checked_frame_len(usize::MAX), None);
        assert_eq!(checked_frame_len(usize::MAX - FRAME_HEADER_LEN + 1), None);
        assert!(Message::try_new(usize::MAX, OP_BINARY, 0).is_none());
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(
                checked_frame_len(u32::MAX as usize),
                Some((u32::MAX, (u32::MAX as usize) + FRAME_HEADER_LEN))
            );
            assert_eq!(checked_frame_len((u32::MAX as usize) + 1), None);
        }
    }

    #[test]
    fn oversized_queue_size_is_refused_before_binding() {
        assert!(TraceIpDriver::start("trace_ip_drv 0 2147483647 2").is_err());
        let over_cap = format!("trace_ip_drv 0 {} 2", MAX_QUEUE_SIZE + 1);
        assert!(TraceIpDriver::start(&over_cap).is_err());
    }

    #[test]
    fn close_retires_listener_and_reservation_for_immediate_rebind() {
        let first = TraceIpDriver::start("trace_ip_drv 0 4 2").expect("start");
        let port = first.listen_port();
        let cmd = format!("trace_ip_drv {port} 4 2");
        assert!(TraceIpDriver::start(&cmd).is_err());

        // Close explicitly while keeping `first` alive; listener, worker thread,
        // and global port reservation must all be retired before `close()` returns.
        first.close();
        assert!(lock(&first.worker).is_none());

        let second = TraceIpDriver::start(&cmd).expect("rebind immediately after close");
        assert_eq!(second.listen_port(), port);
        second.close();
        drop(first);
    }

    fn ring(capacity: usize) -> Inner {
        Inner {
            flags: 0,
            capacity,
            queue: (0..capacity).map(|_| None).collect(),
            start: 0,
            stop: 0,
            in_progress: None,
            listener: None,
            client: None,
            closed: false,
        }
    }

    /// With a one-slot ring the newest slot is also the one being sent: a frame the
    /// client has begun to receive keeps its bytes, and the new message is dropped.
    #[test]
    fn a_started_frame_is_not_rewritten_by_a_later_drop() {
        let mut inner = ring(1);
        let frame = vec![OP_BINARY, 0, 0, 0, 3, 1, 2, 3];
        inner.queue[0] = Some(Message {
            bin: frame.clone(),
            written: 2,
        });
        assert!(inner.enqueue(&[9]));
        let kept = inner.queue[0].as_ref().expect("frame stays queued");
        assert_eq!((kept.bin.clone(), kept.written), (frame, 2));
    }

    /// Splits a trace stream into `(op, number)` frames, or `None` if it is torn.
    fn parse_frames(mut bytes: &[u8]) -> Option<Vec<(u8, u32, Vec<u8>)>> {
        let mut frames = Vec::new();
        while !bytes.is_empty() {
            let header = bytes.get(..FRAME_HEADER_LEN)?;
            let number = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
            bytes = &bytes[FRAME_HEADER_LEN..];
            match header[0] {
                OP_BINARY => {
                    let body = bytes.get(..number as usize)?;
                    frames.push((OP_BINARY, number, body.to_vec()));
                    bytes = &bytes[number as usize..];
                }
                OP_DROP => frames.push((OP_DROP, number, Vec::new())),
                _ => return None,
            }
        }
        Some(frames)
    }

    /// A direct write the socket takes only in part leaves its suffix to send, whatever
    /// the ring size: it is never replaced by a drop frame or discarded, so the client
    /// receives the whole first frame and a well-formed stream after it.
    #[test]
    fn a_partial_direct_write_keeps_its_suffix_in_small_rings() {
        for capacity in [2, 3] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (client, _) = listener.accept().unwrap();
            client.set_nonblocking(true).unwrap();
            peer.set_nonblocking(true).unwrap();

            let body: Vec<u8> = (0..16 * 1024 * 1024)
                .map(|n: usize| (n % 251) as u8)
                .collect();
            let mut inner = ring(capacity);
            inner.client = Some(client);
            assert!(inner.output(&body));
            let frame = inner.in_progress.as_ref().expect("a started frame is kept");
            assert!(frame.written > 0 && frame.written < frame.bin.len());
            assert!(inner.queue[inner.start].is_none(), "capacity {capacity}");
            // Later messages queue, or collapse into a drop frame, behind it.
            for n in 0..4u8 {
                assert!(inner.output(&[n]));
            }
            assert!(inner.in_progress.is_some());

            let mut received = Vec::new();
            let mut chunk = vec![0u8; 1 << 16];
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while inner.has_backlog() {
                assert!(std::time::Instant::now() < deadline, "backlog never sent");
                inner.flush();
                loop {
                    match peer.read(&mut chunk) {
                        Ok(0) => panic!("peer closed early"),
                        Ok(n) => received.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) => panic!("{e}"),
                    }
                }
            }
            // Close the sender, then read the peer to EOF so no byte still in flight is missed.
            inner.client = None;
            loop {
                assert!(std::time::Instant::now() < deadline, "peer never saw EOF");
                match peer.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => received.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            let frames = parse_frames(&received).expect("no torn frame on the wire");
            assert_eq!(frames[0].0, OP_BINARY, "capacity {capacity}");
            assert!(
                frames[0].2 == body,
                "capacity {capacity}: first frame whole"
            );
            if capacity == 3 {
                // In a one-slot ring a message queues behind an empty head and is never sent, as
                // in `trace_ip_drv`.
                assert!(frames.len() > 1, "later messages follow the first frame");
            }
        }
    }

    /// An unstarted drop frame still counts further drops in place.
    #[test]
    fn an_unstarted_drop_frame_keeps_counting() {
        let mut inner = ring(3);
        inner.flags = FLAG_FILL_ALWAYS | FLAG_LISTEN_PORT;
        for n in 0..6u8 {
            inner.output(&[n]);
        }
        let marker = inner.queue[inner.stop].as_ref().expect("marker");
        assert_eq!(marker.bin, vec![OP_DROP, 0, 0, 0, 4]);
    }

    /// A frame the socket takes in several turns arrives whole and in order: each
    /// flush continues from the cursor the previous one left.
    #[test]
    fn flush_resumes_a_partial_frame_from_its_cursor() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (client, _) = listener.accept().unwrap();
        client.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();

        let body: Vec<u8> = (0..16 * 1024 * 1024)
            .map(|n: usize| (n % 251) as u8)
            .collect();
        let mut inner = ring(4);
        inner.client = Some(client);
        assert!(inner.enqueue(&body));
        let mut expected = vec![OP_BINARY];
        expected.extend_from_slice(&(body.len() as u32).to_be_bytes());
        expected.extend_from_slice(&body);

        let mut received = Vec::new();
        let mut chunk = vec![0u8; 1 << 16];
        let mut partial_seen = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while received.len() < expected.len() {
            assert!(
                std::time::Instant::now() < deadline,
                "frame never completed"
            );
            inner.flush();
            partial_seen |= inner.queue[0].as_ref().is_some_and(|m| m.written > 0);
            match peer.read(&mut chunk) {
                Ok(0) => panic!("peer closed early"),
                Ok(n) => received.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        assert!(partial_seen, "the socket buffer forced a partial write");
        assert!(received == expected, "bytes differ");
        assert!(inner.queue[0].is_none());
    }
}
