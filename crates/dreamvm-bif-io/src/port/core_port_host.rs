#![forbid(unsafe_code)]

//! Next-Gen port host bridging OS subprocesses (`{spawn, Cmd}`, `{spawn_executable, Path}`)
//! and socket/pipe drivers directly onto `dreamvm_core_actor::io_port_driver`
//! (`PortTable`, synchronous nonblocking `port_command`, `DirectoryIoTrapHost`,
//! `{Port, {data, ...}}`, `{Port, {exit_status, Code}}`, `{Port, eof}`, `{Port, closed}`,
//! `port_control`, `port_call`, `port_info`).

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[cfg(unix)]
use command_fds::{CommandFdExt, FdMapping};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use crate::port::inet::{CodeServerSource, InetHost, InetProto};
use crate::port::ram_file::{RamFilePort, RamReply};
use crate::port::trace_file::{TraceFileDriver, TraceFileStartError};
use crate::port::trace_ip::TraceIpDriver;
use dreamvm_core_actor::io_port_driver::{
    ActiveMode, DEFAULT_HIGH_WATERMARK, DEFAULT_LOW_WATERMARK, DeferredIoTrapHost,
    DirectoryIoTrapHost, IoTrapHost, PortAtomIds, PortCmdResult, PortConfig as CoreActorPortConfig,
    PortDriver, PortDriverKind, PortError, PortInfo, PortNotice, PortPacketFormat, PortProbeResult,
    PortSyncProbeResult, PortTable, SyncWriteOutcome, deliver_port_notices,
};
use dreamvm_core_actor::kernel::{
    DetachedTerm, PidSlotDirectory, ProcessSlab, SignalEnvelope, SlabCustody,
};
use dreamvm_core_actor::port_trace::{
    self, AlreadyTraced, PortTraceEvent, PortTraceSink, PortTracer, TraceCollector,
};
use dreamvm_core_heap::etf_wire::{RawWordSource, ScalarPair};
use dreamvm_core_heap::origin_alloc::{OriginAlloc, Processes};
use dreamvm_core_heap::region::{alloc_tracked_bin_box, pack_bytes_le_into_proc_vec};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_NORMAL, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_HEAP_BIN, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_CONS,
    TAG_TUPLE,
};
use dreamvm_resources::env_store::EnvStore;

// ============================================================================
// Atom Bundle & Errors
// ============================================================================

/// Pre-interned OTP atom IDs used by [`CorePortHost`] to parse `open_port/2` options and
/// materialize `{Port, {data, ...}}`, `{Port, {exit_status, Code}}`, `{Port, eof}`, and `{Port, closed}`.
#[derive(Clone, Copy, Debug)]
pub struct CorePortAtoms {
    /// `"inet_reply"`
    pub inet_reply: u32,
    /// `"tcp"`
    pub tcp: u32,
    /// `"data"`
    pub data: u32,
    /// `"port"`
    pub port: u32,
    /// `"DOWN"`
    pub down: u32,
    /// `"noproc"`
    pub noproc: u32,
    /// `"normal"`
    pub normal: u32,
    /// `"closed"`
    pub closed: u32,
    /// `"connected"`
    pub connected: u32,
    /// `"trace_ts"`
    pub trace_ts: u32,
    /// `"exit_status"`
    pub exit_status: u32,
    /// `"eof"`
    pub eof: u32,
    /// `"eol"`
    pub eol: u32,
    /// `"noeol"`
    pub noeol: u32,
    /// `"line"`
    pub line: u32,
    /// `"binary"`
    pub binary: u32,
    /// `"list"`
    pub list: u32,
    /// `"stream"`
    pub stream: u32,
    /// `"packet"`
    pub packet: u32,
    /// `"use_stdio"`
    pub use_stdio: u32,
    /// `"nouse_stdio"`
    pub nouse_stdio: u32,
    /// `"stderr_to_stdout"`
    pub stderr_to_stdout: u32,
    /// `"env"`
    pub env: u32,
    /// `"cd"`
    pub cd: u32,
    /// `"args"`
    pub args: u32,
    /// `"arg0"`
    pub arg0: u32,
    /// `"in"`
    pub in_atom: u32,
    /// `"out"`
    pub out_atom: u32,
    /// `"spawn"`
    pub spawn: u32,
    /// `"spawn_executable"`
    pub spawn_executable: u32,
    /// `"spawn_driver"`
    pub spawn_driver: u32,
    /// `"fd"`
    pub fd: u32,
    /// `"busy_limits_port"`
    pub busy_limits_port: u32,
    /// `"busy_limits_msgq"`
    pub busy_limits_msgq: u32,
    /// `"disabled"`
    pub disabled: u32,
    /// `"ebadf"`
    pub ebadf: u32,
    /// `"hide"`
    pub hide: u32,
    /// `"overlapped_io"`
    pub overlapped_io: u32,
    /// `"parallelism"`
    pub parallelism: u32,
}

impl CorePortAtoms {
    /// Interns all port host atoms in `atoms`.
    pub fn new(atoms: &AtomTable) -> Self {
        Self {
            inet_reply: atoms.intern("inet_reply"),
            tcp: atoms.intern("tcp"),
            data: atoms.intern("data"),
            port: atoms.intern("port"),
            down: atoms.intern("DOWN"),
            noproc: atoms.intern("noproc"),
            normal: ATOM_NORMAL,
            closed: atoms.intern("closed"),
            connected: atoms.intern("connected"),
            trace_ts: atoms.intern("trace_ts"),
            exit_status: atoms.intern("exit_status"),
            eof: atoms.intern("eof"),
            eol: atoms.intern("eol"),
            noeol: atoms.intern("noeol"),
            line: atoms.intern("line"),
            binary: atoms.intern("binary"),
            list: atoms.intern("list"),
            stream: atoms.intern("stream"),
            packet: atoms.intern("packet"),
            use_stdio: atoms.intern("use_stdio"),
            nouse_stdio: atoms.intern("nouse_stdio"),
            stderr_to_stdout: atoms.intern("stderr_to_stdout"),
            env: atoms.intern("env"),
            cd: atoms.intern("cd"),
            args: atoms.intern("args"),
            arg0: atoms.intern("arg0"),
            in_atom: atoms.intern("in"),
            out_atom: atoms.intern("out"),
            spawn: atoms.intern("spawn"),
            spawn_executable: atoms.intern("spawn_executable"),
            spawn_driver: atoms.intern("spawn_driver"),
            fd: atoms.intern("fd"),
            busy_limits_port: atoms.intern("busy_limits_port"),
            busy_limits_msgq: atoms.intern("busy_limits_msgq"),
            disabled: atoms.intern("disabled"),
            ebadf: atoms.intern("ebadf"),
            hide: atoms.intern("hide"),
            overlapped_io: atoms.intern("overlapped_io"),
            parallelism: atoms.intern("parallelism"),
        }
    }

    /// Projects the core [`PortAtomIds`] expected by [`DirectoryIoTrapHost`].
    pub const fn as_port_atom_ids(self) -> PortAtomIds {
        PortAtomIds {
            inet_reply: self.inet_reply,
            tcp: self.tcp,
            data: self.data,
            down: self.down,
            noproc: self.noproc,
            normal: self.normal,
            closed: self.closed,
            connected: self.connected,
            trace_ts: self.trace_ts,
        }
    }
}

/// Audit callback invoked when a sandboxed port policy denies an operation (`(kind, target)`).
pub type PortAuditCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Factory constructing an in-process [`PortDriver`] for `{spawn, Name}` in a sandboxed isolate.
pub type VirtualPortFactory = Arc<dyn Fn(&str) -> Option<Box<dyn PortDriver>> + Send + Sync>;

/// Capability policy governing `open_port/2` on [`CorePortHost`].
#[derive(Clone, Default)]
pub enum CorePortPolicy {
    /// Unrestricted OS subprocess, FD, and driver ports (`VmProfile::TrustedNode` default).
    #[default]
    AllowAll,
    /// Sandboxed isolate policy: denies all OS subprocesses (`{spawn, ...}` unless matched by
    /// `virtual_ports`, `{spawn_executable, ...}`, `{fd, ...}`, `trace_ip`, `trace_file`) with
    /// `eperm` (`ErrorKind::PermissionDenied`) before creating any OS process or adopting an FD.
    Sandboxed {
        /// Whether in-memory `ram_file_drv` ports are permitted.
        allow_ram_file: bool,
        /// Optional factory for named in-process Rust virtual port drivers.
        virtual_ports: Option<VirtualPortFactory>,
        /// Optional audit callback invoked on denied port creation.
        audit: Option<PortAuditCallback>,
    },
}

impl core::fmt::Debug for CorePortPolicy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::AllowAll => f.write_str("AllowAll"),
            Self::Sandboxed {
                allow_ram_file,
                virtual_ports,
                ..
            } => f
                .debug_struct("Sandboxed")
                .field("allow_ram_file", allow_ram_file)
                .field("has_virtual_ports", &virtual_ports.is_some())
                .finish(),
        }
    }
}

/// Errors returned by [`CorePortHost`] operations (`badarg`, `badopt`, `system_limit`, `io`).
#[derive(Debug)]
pub enum CorePortErr {
    /// Invalid port argument or driver error (`badarg`).
    BadArg,
    /// Invalid `open_port/2` option (`badopt`).
    BadOpt,
    /// caller is not the port's connected owner.
    NotOwner,
    /// Port is already closed.
    Closed,
    /// Target process is not alive (`noproc`).
    NoProc,
    /// `+Q` port count or buffer cap reached (`system_limit`).
    SystemLimit,
    /// Underlying OS spawn or pipe failure.
    Io(std::io::Error),
}

impl core::fmt::Display for CorePortErr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadArg => f.write_str("badarg"),
            Self::BadOpt => f.write_str("badopt"),
            Self::NotOwner => f.write_str("not_owner"),
            Self::Closed => f.write_str("closed"),
            Self::NoProc => f.write_str("noproc"),
            Self::SystemLimit => f.write_str("system_limit"),
            Self::Io(e) => write!(f, "port I/O error: {e}"),
        }
    }
}

impl std::error::Error for CorePortErr {}

impl From<PortError> for CorePortErr {
    fn from(value: PortError) -> Self {
        match value {
            PortError::BadArg => Self::BadArg,
            PortError::NotOwner => Self::NotOwner,
            PortError::Closed => Self::Closed,
            PortError::NoProc => Self::NoProc,
            PortError::SystemLimit => Self::SystemLimit,
        }
    }
}

impl From<std::io::Error> for CorePortErr {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

// ============================================================================
// Framing & Options Configuration (`open_port/2`)
// ============================================================================

/// Framing mode for OS command & pipe ports (`stream` | `{packet, 1|2|4}` | `line` | `{line, N}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CorePortFraming {
    /// Unframed raw stream (`stream`).
    #[default]
    Stream,
    /// Length-prefixed packets (`{packet, 1 | 2 | 4}`).
    Packet(u8),
    /// Line-buffered delivery (`line` / `{line, max}`).
    Line(usize),
}

/// Port target specification (`{spawn, Cmd}` | `{spawn_executable, Path}` | built-in driver).
#[derive(Clone)]
pub enum CorePortOpenName {
    /// `{spawn, Cmd}` executed via `/bin/sh -c <Cmd>`.
    Spawn(String),
    /// `{spawn_executable, Path}` executed directly without shell interpolation.
    SpawnExecutable(String),
    /// `{fd, In, Out}`: the VM's own inherited descriptors, with no child process.
    Fd {
        /// The descriptor the port reads.
        input: i64,
        /// The descriptor `port_command` writes.
        output: i64,
    },
    /// Linked-in in-memory file driver (`ram_file_drv`), backing `file:open(Data, [ram, ...])`.
    /// Carries the full open command, which is also the port's `name`.
    RamFile(String),
    /// Linked-in `runtime_tools` trace port (`trace_ip_drv`), backing `dbg:trace_port(ip, _)`.
    /// Carries the full open command (`"trace_ip_drv <Port> <QueueSize> <Flags>"`).
    TraceIp(String),
    /// Linked-in `runtime_tools` trace file (`trace_file_drv`), backing
    /// `dbg:trace_port(file, _)`, with the full open command.
    TraceFile(String),
    /// Linked-in classic socket driver (`tcp_inet` / `udp_inet`), backing `prim_inet`,
    /// with the full open command.
    Inet(InetProto, String),
}

impl CorePortOpenName {
    /// The port's `name`: the command it was opened with, or `"In/Out"` for an
    /// `{fd, In, Out}` port.
    #[must_use]
    pub fn command(&self) -> String {
        match self {
            Self::Spawn(c)
            | Self::SpawnExecutable(c)
            | Self::RamFile(c)
            | Self::TraceIp(c)
            | Self::TraceFile(c)
            | Self::Inet(_, c) => c.clone(),
            Self::Fd { input, output } => format!("{input}/{output}"),
        }
    }
}

/// Options governing [`CorePortHost::open_port`] (`open_port/2`).
#[derive(Clone, Debug)]
pub struct CorePortOpenOpts {
    /// Framing (`stream`, `{packet, 1|2|4}`, `{line, max}`).
    pub framing: CorePortFraming,
    /// `true` => `{Port, {data, Binary}}`; `false` => `{Port, {data, List}}` (OTP default).
    pub binary_mode: bool,
    /// Deliver `{Port, {exit_status, Code}}` upon child process exit.
    pub exit_status: bool,
    /// Soft-EOF mode (`{Port, eof}` without immediate port close).
    pub eof: bool,
    /// `true` => `use_stdio` (fds 0/1); `false` => `nouse_stdio` (fds 3/4).
    pub use_stdio: bool,
    /// Redirect child stderr into stdout pipe (`stderr_to_stdout`).
    pub stderr_to_stdout: bool,
    /// Read child stdout (`in`).
    pub read: bool,
    /// Write child stdin (`out`).
    pub write: bool,
    /// Environment overrides (`None` clears the variable).
    pub env: Vec<(String, Option<String>)>,
    /// Working directory (`{cd, Dir}`).
    pub cd: Option<String>,
    /// Explicit argv elements (`{args, [...]}` for `spawn_executable`).
    pub args: Vec<String>,
    /// Explicit `argv[0]` (`{arg0, Name}` for `spawn_executable`).
    pub arg0: Option<String>,
    /// Output queue busy high watermark.
    pub high_watermark: usize,
    /// Output queue busy low watermark.
    pub low_watermark: usize,
    /// Active packet delivery mode (`ActiveMode::True` by default for OS ports).
    pub active_mode: ActiveMode,
    /// Packet tuple format (`PortData` `{Port, {data, ...}}` or `TcpPacket`).
    pub packet_format: PortPacketFormat,
    /// Emit `{inet_reply, Port, ok}` on synchronous/queued `port_command`.
    pub emit_inet_reply: bool,
    /// `{parallelism, Bool}`, which `port_info(Port, parallelism)` reports.
    pub parallelism: bool,
}

impl Default for CorePortOpenOpts {
    fn default() -> Self {
        Self {
            framing: CorePortFraming::Stream,
            binary_mode: false,
            exit_status: false,
            eof: false,
            use_stdio: true,
            stderr_to_stdout: false,
            read: true,
            write: true,
            env: Vec::new(),
            cd: None,
            args: Vec::new(),
            arg0: None,
            high_watermark: DEFAULT_HIGH_WATERMARK,
            low_watermark: DEFAULT_LOW_WATERMARK,
            active_mode: ActiveMode::True,
            packet_format: PortPacketFormat::PortData,
            emit_inet_reply: false,
            parallelism: false,
        }
    }
}

// ============================================================================
// 0-`sret`, 0-`panic_bounds_check` Hot Probes
// ============================================================================

/// Zero-`sret`, zero-bounds-panic probe checking whether `buf` holds a complete `{packet, 1|2|4}` frame.
///
/// Returns `ScalarPair { lo: payload_len, hi: header_len }` (`hi == 0` if incomplete/invalid).
#[inline(never)]
pub fn core_port_packet_header_probe(buf: &[u8], packet_width: u8) -> ScalarPair {
    match packet_width {
        1 => {
            let Some((&len, rest)) = buf.split_first() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            let n = usize::from(len);
            if rest.len() >= n {
                ScalarPair {
                    lo: n as u64,
                    hi: 1,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        2 => {
            let Some((hdr, rest)) = buf.split_first_chunk::<2>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            let n = usize::from(u16::from_be_bytes(*hdr));
            if rest.len() >= n {
                ScalarPair {
                    lo: n as u64,
                    hi: 2,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        4 => {
            let Some((hdr, rest)) = buf.split_first_chunk::<4>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            let n = u32::from_be_bytes(*hdr) as usize;
            if rest.len() >= n {
                ScalarPair {
                    lo: n as u64,
                    hi: 4,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        _ => ScalarPair { lo: 0, hi: 0 },
    }
}

// ============================================================================
// Incremental Packet & Line Framer (0-AST)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum FramedInboundItem {
    Data(Vec<u8>),
    Line { eol: bool, bytes: Vec<u8> },
}

/// Hard cap on inbound `{packet, 1 | 2 | 4}` payload size (`64 MiB`).
pub const MAX_PORT_PACKET_BYTES: usize = 64 * 1024 * 1024;

struct CorePortFramer {
    mode: CorePortFraming,
    max_packet_bytes: usize,
    pending: Vec<u8>,
    cr_held: bool,
}

#[inline]
fn push_line_content_byte(
    pending: &mut Vec<u8>,
    cap: usize,
    b: u8,
    out: &mut Vec<FramedInboundItem>,
) {
    if pending.len() >= cap {
        let bytes = core::mem::take(pending);
        out.push(FramedInboundItem::Line { eol: false, bytes });
    }
    pending.push(b);
}

impl CorePortFramer {
    fn with_max_packet_bytes(mode: CorePortFraming, max_packet_bytes: usize) -> Self {
        Self {
            mode,
            max_packet_bytes: max_packet_bytes.clamp(1, MAX_PORT_PACKET_BYTES),
            pending: Vec::new(),
            cr_held: false,
        }
    }

    fn push_bytes(&mut self, chunk: &[u8]) -> Result<Vec<FramedInboundItem>, CorePortErr> {
        let mut out = Vec::new();
        match self.mode {
            CorePortFraming::Stream => {
                if !chunk.is_empty() {
                    out.push(FramedInboundItem::Data(chunk.to_vec()));
                }
            }
            CorePortFraming::Packet(width) => {
                let hdr_len = usize::from(width);
                if self
                    .pending
                    .len()
                    .saturating_add(chunk.len())
                    .saturating_sub(hdr_len)
                    > self.max_packet_bytes
                {
                    self.pending = Vec::new();
                    return Err(CorePortErr::SystemLimit);
                }
                self.pending.extend_from_slice(chunk);
                let mut pos = 0usize;
                while let Some(slice) = self.pending.get(pos..) {
                    // Reject oversize packet headers immediately before buffering unbounded bytes!
                    let declared_opt = match width {
                        1 => slice.first().map(|&n| usize::from(n)),
                        2 => slice
                            .split_first_chunk::<2>()
                            .map(|(h, _)| usize::from(u16::from_be_bytes(*h))),
                        4 => slice
                            .split_first_chunk::<4>()
                            .map(|(h, _)| u32::from_be_bytes(*h) as usize),
                        _ => return Err(CorePortErr::BadArg),
                    };
                    let Some(declared_len) = declared_opt else {
                        break;
                    };
                    if declared_len > self.max_packet_bytes {
                        self.pending = Vec::new();
                        return Err(CorePortErr::SystemLimit);
                    }

                    let probe = core_port_packet_header_probe(slice, width);
                    if probe.hi == 0 {
                        break;
                    }
                    let pay_len = probe.lo as usize;
                    let total = hdr_len.saturating_add(pay_len);
                    let Some(payload) = slice.get(hdr_len..total) else {
                        break;
                    };
                    out.push(FramedInboundItem::Data(payload.to_vec()));
                    pos = pos.saturating_add(total);
                }
                if pos > 0 {
                    if pos == self.pending.len() {
                        self.pending.clear();
                    } else {
                        self.pending.drain(..pos);
                    }
                }
            }
            CorePortFraming::Line(max_len) => {
                let cap = max_len.max(1);
                for &b in chunk {
                    if self.cr_held {
                        self.cr_held = false;
                        if b == b'\n' {
                            let bytes = core::mem::take(&mut self.pending);
                            out.push(FramedInboundItem::Line { eol: true, bytes });
                            continue;
                        }
                        // Bare `\r` not followed by `\n` is ordinary line content in OTP!
                        push_line_content_byte(&mut self.pending, cap, b'\r', &mut out);
                    }
                    if b == b'\n' {
                        let bytes = core::mem::take(&mut self.pending);
                        out.push(FramedInboundItem::Line { eol: true, bytes });
                    } else if b == b'\r' {
                        self.cr_held = true;
                    } else {
                        push_line_content_byte(&mut self.pending, cap, b, &mut out);
                    }
                }
            }
        }
        Ok(out)
    }

    fn flush_eof(&mut self) -> Vec<FramedInboundItem> {
        let mut out = Vec::new();
        if let CorePortFraming::Line(max_len) = self.mode {
            let cap = max_len.max(1);
            if self.cr_held {
                self.cr_held = false;
                push_line_content_byte(&mut self.pending, cap, b'\r', &mut out);
            }
            if !self.pending.is_empty() {
                let bytes = core::mem::take(&mut self.pending);
                out.push(FramedInboundItem::Line { eol: false, bytes });
            }
        }
        out
    }
}

// ============================================================================
// `#![forbid(unsafe_code)]` Nonblocking OS Spawn `PortDriver`
// ============================================================================

/// Synchronous nonblocking OS child-process [`PortDriver`] (`#![forbid(unsafe_code)]`).
pub struct OsSpawnPortDriver {
    driver_name: &'static str,
    os_pid: AtomicU32,
    closed: AtomicBool,
    writable: bool,
    ebadf_atom: u32,
    /// Shared with a running [`WriteDrain`] thread while it waits for the pipe.
    stdin: Mutex<Option<Arc<std::fs::File>>>,
    child: Mutex<Option<Child>>,
    /// Set once the port is in the table: what the drain thread retries.
    drain: std::sync::OnceLock<WriteDrain>,
    /// A drain thread is running.
    draining: AtomicBool,
    /// A write would have blocked since the drain thread last retried.
    drain_wanted: AtomicBool,
}

/// The port an [`OsSpawnPortDriver`] belongs to. When the child's stdin pipe
/// is full, the table queues the output and a drain thread retries it once the
/// pipe is writable, as OTP's `ready_output` callback does
/// (`sys_drivers.c`). This resumes the senders a busy port suspended.
/// The handles are weak: the table owns the driver.
struct WriteDrain {
    port: RawWord,
    table: Weak<PortTable>,
    host: Weak<DirectoryIoTrapHost>,
}

impl OsSpawnPortDriver {
    fn new(
        driver_name: &'static str,
        os_pid: u32,
        writable: bool,
        ebadf_atom: u32,
        stdin: Option<std::fs::File>,
        child: Option<Child>,
    ) -> Self {
        Self {
            driver_name,
            os_pid: AtomicU32::new(os_pid),
            closed: AtomicBool::new(false),
            writable,
            ebadf_atom,
            stdin: Mutex::new(stdin.map(Arc::new)),
            child: Mutex::new(child),
            drain: std::sync::OnceLock::new(),
            draining: AtomicBool::new(false),
            drain_wanted: AtomicBool::new(false),
        }
    }

    /// Asks for queued output to be retried once stdin is writable, starting
    /// the drain thread if none is running.
    fn request_drain(self: &Arc<Self>) {
        self.drain_wanted.store(true, Ordering::Release);
        if self.drain.get().is_none() || self.draining.swap(true, Ordering::AcqRel) {
            return;
        }
        let driver = Arc::clone(self);
        std::thread::spawn(move || driver.run_drain());
    }

    fn run_drain(&self) {
        let Some(drain) = self.drain.get() else {
            return;
        };
        loop {
            if !self.drain_wanted.swap(false, Ordering::AcqRel) {
                self.draining.store(false, Ordering::Release);
                // A write that blocked after the swap above and saw this thread
                // still running is retried here.
                if self.drain_wanted.load(Ordering::Acquire)
                    && !self.draining.swap(true, Ordering::AcqRel)
                {
                    continue;
                }
                return;
            }
            if !self.wait_writable() {
                self.draining.store(false, Ordering::Release);
                return;
            }
            let (Some(table), Some(host)) = (drain.table.upgrade(), drain.host.upgrade()) else {
                self.draining.store(false, Ordering::Release);
                return;
            };
            let _ = table.on_io_writable(drain.port, host.as_ref());
        }
    }

    /// Waits until stdin can take more bytes; `false` once the port is closed.
    fn wait_writable(&self) -> bool {
        loop {
            if self.closed.load(Ordering::Acquire) {
                return false;
            }
            let Some(stdin) = lock_poisoned(&self.stdin).clone() else {
                return false;
            };
            // A short timeout keeps a closed port's pipe from staying open.
            if poll_writable(&stdin, std::time::Duration::from_millis(10)) {
                return true;
            }
        }
    }

    /// Returns the OS process identifier of the spawned child.
    pub fn os_pid(&self) -> u32 {
        self.os_pid.load(Ordering::Acquire)
    }

    fn take_child(&self) -> Option<Child> {
        match self.child.lock() {
            Ok(mut g) => g.take(),
            Err(p) => p.into_inner().take(),
        }
    }

    /// Lets the child outlive its port, as OTP does: the spawn driver's `stop`
    /// only closes the pipes (`sys_drivers.c`), so the child sees end of input
    /// and runs on. A reaper thread waits for it so no zombie remains.
    fn release_to_reaper(&self) {
        if let Some(mut child) = self.take_child() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    fn wait_for_natural_exit(&self) -> Option<ExitStatus> {
        let mut backoff_ms = 1u64;
        loop {
            if self.closed.load(Ordering::Acquire) {
                self.release_to_reaper();
                return None;
            }
            let polled = {
                let mut guard = match self.child.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                let child_ref = guard.as_mut()?;
                match child_ref.try_wait() {
                    Ok(Some(status)) => {
                        *guard = None;
                        Some(Some(status))
                    }
                    Ok(None) => None,
                    Err(_) => {
                        *guard = None;
                        Some(None)
                    }
                }
            };
            if let Some(done) = polled {
                return done;
            }
            std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
            backoff_ms = (backoff_ms + 1).min(10);
        }
    }
}

impl PortDriver for OsSpawnPortDriver {
    fn driver_name(&self) -> &'static str {
        self.driver_name
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        if self.closed.load(Ordering::Acquire) {
            return SyncWriteOutcome::Closed(0);
        }
        if !self.writable {
            return SyncWriteOutcome::Closed(self.ebadf_atom);
        }
        let guard = lock_poisoned(&self.stdin);
        let Some(file) = guard.as_deref() else {
            return SyncWriteOutcome::Closed(0);
        };
        let mut file = file;
        match file.write(data) {
            Ok(0) if !data.is_empty() => SyncWriteOutcome::Closed(0),
            Ok(n) if n == data.len() => SyncWriteOutcome::Completed,
            Ok(n) => SyncWriteOutcome::Partial { written: n },
            Err(e) if e.kind() == ErrorKind::WouldBlock => SyncWriteOutcome::WouldBlock,
            Err(_) => SyncWriteOutcome::Closed(0),
        }
    }

    /// The spawn driver has no `control` callback: `port_control/3` is `badarg`.
    fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(dreamvm_core_word::ATOM_BADARG)
    }

    /// Nor a `call` callback.
    fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(dreamvm_core_word::ATOM_BADARG)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        {
            let mut guard = match self.stdin.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *guard = None;
        }
        self.release_to_reaper();
    }
}

// ============================================================================
// `CorePortHost` Bridging `PortTable` + `DirectoryIoTrapHost` + OS Children
// ============================================================================

#[derive(Clone, Debug)]
struct PortRuntimeMeta {
    name_label: String,
    os_pid: Option<u32>,
    framing: CorePortFraming,
    binary_mode: bool,
    exit_status: bool,
    eof: bool,
    parallelism: bool,
    extra_input_bytes: u64,
    extra_input_msgs: u64,
}

/// High-level port host bridging OS subprocesses and built-in drivers directly onto
/// [`PortTable`] and [`DirectoryIoTrapHost`] (`PidSlotDirectory`).
pub struct CorePortHost {
    /// Generational `PortTable` (`IMM_PORT_TAG = 0x19`).
    pub table: Arc<PortTable>,
    /// Direct signal delivery host targeting `PidSlotDirectory`.
    pub trap_host: Arc<DirectoryIoTrapHost>,
    /// Pre-interned port atoms.
    pub atoms: CorePortAtoms,
    /// Configured inbound/outbound buffer cap (`max_buffer_bytes`).
    max_buffer_bytes: usize,
    /// Per-live-port framing & delivery metadata keyed by `port_word.0`.
    metas: Arc<Mutex<HashMap<u64, PortRuntimeMeta>>>,
    /// The term each live port holds for `erlang:port_set_data/2`, keyed by
    /// `port_word.0`. A closed port's entry is unreachable (its generation is
    /// retired) and is dropped by the next `set_port_data`.
    data: Mutex<HashMap<u64, DetachedTerm>>,
    /// Live `ram_file_drv` ports keyed by `port_word.0`. The driver owns the state; a dead
    /// port's weak entry is pruned on the next lookup.
    ram_files: Mutex<HashMap<u64, Weak<Mutex<RamFilePort>>>>,
    /// The VM's environment table, which every spawned child starts from.
    environment: Arc<EnvStore>,
    /// The `tcp_inet` / `udp_inet` drivers' shared state.
    inet: Arc<InetHost>,
    /// For drivers that name a POSIX error when they end their port.
    atom_table: Arc<AtomTable>,
    /// Capability policy governing `open_port/2`.
    policy: std::sync::RwLock<CorePortPolicy>,
}

impl CorePortHost {
    /// Creates a new `CorePortHost` wired onto `dir` (`PidSlotDirectory`) and `atoms`.
    /// `code` reads the VM's current code server, whose tables the `tcp_inet` and
    /// `udp_inet` drivers decode caller tags against.
    pub fn new(
        dir: Arc<PidSlotDirectory>,
        atoms: &Arc<AtomTable>,
        code: CodeServerSource,
        max_ports: usize,
        max_buffer_bytes: usize,
    ) -> Self {
        let port_atoms = CorePortAtoms::new(atoms);
        let table = Arc::new(PortTable::new(
            max_ports,
            max_buffer_bytes,
            port_atoms.noproc,
            port_atoms.closed,
        ));
        let trap_host = Arc::new(DirectoryIoTrapHost::new(dir, port_atoms.as_port_atom_ids()));
        let inet = Arc::new(InetHost::new(
            Arc::clone(&table),
            Arc::clone(&trap_host),
            Arc::clone(atoms),
            code,
        ));
        Self {
            table,
            trap_host,
            atoms: port_atoms,
            max_buffer_bytes: max_buffer_bytes.max(1),
            metas: Arc::new(Mutex::new(HashMap::new())),
            data: Mutex::new(HashMap::new()),
            ram_files: Mutex::new(HashMap::new()),
            environment: Arc::new(EnvStore::from_host()),
            inet,
            atom_table: Arc::clone(atoms),
            policy: std::sync::RwLock::new(CorePortPolicy::AllowAll),
        }
    }

    /// Configures the [`CorePortPolicy`] enforced by [`Self::open_port`].
    pub fn set_port_policy(&self, policy: CorePortPolicy) {
        *self
            .policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
    }

    /// Number of currently open ports tracked in `metas` (used by `SNAP-1` pre-I/O readiness check).
    #[must_use]
    pub fn active_external_port_count(&self) -> usize {
        lock_poisoned(&self.metas)
            .keys()
            .filter(|&&raw_port| self.table.lookup_probe(RawWord(raw_port)).is_alive())
            .count()
    }

    /// Spawn children from `environment`, the owning VM's table, instead of
    /// a snapshot of the host environment.
    #[must_use]
    pub fn with_environment(mut self, environment: Arc<EnvStore>) -> Self {
        self.environment = environment;
        self
    }

    /// Supply the `SendfileSource` lookup so classic `file:sendfile/2,5` on
    /// `tcp_inet` streams immutable bundled archive files as well as host FDs.
    #[must_use]
    pub fn with_sendfile_source_lookup(
        self,
        lookup: dreamvm_resources::SendfileSourceLookup,
    ) -> Self {
        self.inet.set_sendfile_source_lookup(Some(lookup));
        self
    }

    /// Lock-free `16 B` port lookup probe (`0` `sret` spill).
    #[inline(never)]
    pub fn lookup_probe(&self, port: RawWord) -> PortProbeResult {
        self.table.lookup_probe(port)
    }

    /// Lock-free `16 B` synchronous `port_command` probe (`0` `sret` spill).
    #[inline(never)]
    pub fn port_command_sync_probe(
        &self,
        port: RawWord,
        data: &[u8],
        flags: u32,
    ) -> PortSyncProbeResult {
        self.table.port_command_sync_probe(port, data, flags)
    }

    /// Opens a port directly from raw BEAM terms `{spawn | spawn_executable, ...}` and `Opts`.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if the arguments or options are invalid or spawning the port fails.
    #[allow(clippy::too_many_arguments)]
    pub fn open_port_raw(
        &self,
        sched_home: u16,
        owner_pid: RawWord,
        src: &impl RawWordSource,
        name_word: RawWord,
        opts_word: RawWord,
        atoms: &AtomTable,
        traces: &mut dyn PortTraceSink,
    ) -> Result<RawWord, CorePortErr> {
        let (name, opts) =
            parse_core_open_port_args(src, name_word, opts_word, atoms, &self.atoms)?;
        let command = name.command();
        // The tracing the port inherits from `new_ports`, read before the port
        // opens so a port that closes at once still reports its opening.
        let tracers = self.trap_host.new_port_tracers();
        let port = self.open_port(sched_home, owner_pid, name, opts)?;
        // `erts_open_driver` reports the opening, then `open_port/2` the link
        // to the opener.
        let open = PortTraceEvent::new(
            port,
            &tracers,
            port_trace::flags::PORTS,
            port_trace::ATOM_OPEN,
            || {
                // The name's bytes as a Latin-1 atom, cut to the longest atom
                // (`erts_atom_put(.., ERTS_ATOM_ENC_LATIN1, 1)`).
                let name: String = command.bytes().take(255).map(char::from).collect();
                vec![
                    port_trace::word(owner_pid),
                    port_trace::word(RawWord::atom(atoms.intern(&name))),
                ]
            },
        );
        let linked = PortTraceEvent::new(
            port,
            &tracers,
            port_trace::flags::PORTS,
            port_trace::ATOM_GETTING_LINKED,
            || vec![port_trace::word(owner_pid)],
        );
        self.in_call(traces, |host| {
            open.into_iter()
                .chain(linked)
                .for_each(|event| host.deliver_port_trace(event));
        });
        Ok(port)
    }

    /// Runs a process's call into the port table with a host that hands the
    /// port's trace messages to `traces` as the port reports them.
    fn in_call<R>(
        &self,
        traces: &mut dyn PortTraceSink,
        f: impl FnOnce(&dyn IoTrapHost) -> R,
    ) -> R {
        f(&TraceCollector::new(&self.trap_host, traces))
    }

    /// `erlang:trace(Port, How, Flags)` for one session; `None` for a closed port.
    pub fn set_tracing(
        &self,
        port: RawWord,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: RawWord,
    ) -> Option<Result<(), AlreadyTraced>> {
        let dir = &self.trap_host.dir;
        // The table probe takes no slot lock, so a port may trace itself.
        let tracer_alive = |t: RawWord| match t.as_port() {
            Some(_) => self.table.lookup_probe(t).is_alive(),
            None => dir.is_alive(t),
        };
        self.table
            .set_tracing(port, session, on, mask, tracer, tracer_alive)
    }

    /// The sessions tracing a live port.
    #[must_use]
    pub fn tracing(&self, port: RawWord) -> Option<Vec<PortTracer>> {
        self.table.tracing(port)
    }

    /// Stops a destroyed session's tracing of every port.
    pub fn clear_session_tracing(&self, session: i64) {
        self.table.clear_session_tracing(session);
    }

    /// Opens an OS subprocess, pipe, or simulated TCP port inside `PortTable`.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if options conflict or opening/spawning the port driver fails.
    pub fn open_port(
        &self,
        sched_home: u16,
        owner_pid: RawWord,
        name: CorePortOpenName,
        opts: CorePortOpenOpts,
    ) -> Result<RawWord, CorePortErr> {
        if !opts.use_stdio && opts.stderr_to_stdout {
            return Err(CorePortErr::BadOpt);
        }
        if owner_pid.as_pid().is_none() {
            return Err(CorePortErr::BadArg);
        }
        let policy = self
            .policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let table_cfg = CoreActorPortConfig {
            high_watermark: opts.high_watermark.max(1),
            low_watermark: opts.low_watermark.min(opts.high_watermark.max(1)),
            active_mode: opts.active_mode,
            packet_format: opts.packet_format,
            emit_inet_reply: opts.emit_inet_reply,
        };
        if let CorePortPolicy::Sandboxed {
            allow_ram_file,
            virtual_ports,
            audit,
        } = &policy
        {
            match &name {
                CorePortOpenName::RamFile(cmd) if !*allow_ram_file => {
                    if let Some(cb) = audit {
                        cb("ram_file", cmd);
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::RamFile(_) | CorePortOpenName::Inet(_, _) => {}
                CorePortOpenName::Spawn(cmd_str) => {
                    if let Some(factory) = virtual_ports
                        && let Some(driver) = factory(cmd_str)
                    {
                        let port = self.table.open_port(
                            sched_home,
                            owner_pid,
                            PortDriverKind::Custom(driver),
                            table_cfg,
                            self.trap_host.as_ref(),
                        )?;
                        self.record_meta(port, cmd_str.clone(), None, &opts);
                        return Ok(port);
                    }
                    if let Some(cb) = audit {
                        cb("spawn", cmd_str);
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::SpawnExecutable(path) => {
                    if let Some(cb) = audit {
                        cb("spawn_executable", path);
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::Fd { input, output } => {
                    if let Some(cb) = audit {
                        cb("fd", &format!("{input}:{output}"));
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::TraceIp(cmd) => {
                    if let Some(cb) = audit {
                        cb("trace_ip", cmd);
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::TraceFile(cmd) => {
                    if let Some(cb) = audit {
                        cb("trace_file", cmd);
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
            }
        }

        match name {
            CorePortOpenName::RamFile(command) => {
                let state = Arc::new(Mutex::new(RamFilePort::new(opts.binary_mode)));
                let port = self.table.open_port(
                    sched_home,
                    owner_pid,
                    PortDriverKind::Custom(Box::new(RamFileDriver {
                        state: Arc::clone(&state),
                    })),
                    table_cfg,
                    self.trap_host.as_ref(),
                )?;
                self.record_meta(port, command, None, &opts);
                lock_poisoned(&self.ram_files).insert(port.0, Arc::downgrade(&state));
                Ok(port)
            }
            CorePortOpenName::Inet(proto, command) => {
                let port =
                    self.inet
                        .open(proto, sched_home, owner_pid, opts.binary_mode, table_cfg)?;
                self.record_meta(port, command, None, &opts);
                Ok(port)
            }
            CorePortOpenName::TraceIp(command) => {
                let driver = TraceIpDriver::start(&command).map_err(|_| {
                    CorePortErr::Io(std::io::Error::from(std::io::ErrorKind::InvalidInput))
                })?;
                let port = self.table.open_port(
                    sched_home,
                    owner_pid,
                    PortDriverKind::Custom(Box::new(driver)),
                    table_cfg,
                    self.trap_host.as_ref(),
                )?;
                self.record_meta(port, command, None, &opts);
                Ok(port)
            }
            CorePortOpenName::TraceFile(command) => {
                let driver = TraceFileDriver::start(&command, Arc::clone(&self.atom_table))
                    .map_err(|err| match err {
                        TraceFileStartError::BadArg => CorePortErr::BadArg,
                        TraceFileStartError::Io(err) => CorePortErr::Io(err),
                    })?;
                let port = self.table.open_port(
                    sched_home,
                    owner_pid,
                    PortDriverKind::Custom(Box::new(driver.clone())),
                    table_cfg,
                    self.trap_host.as_ref(),
                )?;
                let host: Weak<DirectoryIoTrapHost> = Arc::downgrade(&self.trap_host);
                driver.attach(port, Arc::downgrade(&self.table), host);
                self.record_meta(port, command, None, &opts);
                Ok(port)
            }
            CorePortOpenName::Spawn(cmd_str) => {
                let mut cmd = Command::new("/bin/sh");
                cmd.arg("-c").arg(&cmd_str);
                self.spawn_command_port(
                    "spawn", cmd_str, cmd, sched_home, owner_pid, table_cfg, &opts,
                )
            }
            CorePortOpenName::Fd { input, output } => {
                self.open_fd_port(input, output, sched_home, owner_pid, table_cfg, &opts)
            }
            CorePortOpenName::SpawnExecutable(path) => {
                if path.is_empty() {
                    return Err(CorePortErr::BadArg);
                }
                let mut cmd = Command::new(&path);
                cmd.args(&opts.args);
                #[cfg(unix)]
                if let Some(ref arg0) = opts.arg0 {
                    use std::os::unix::process::CommandExt;
                    cmd.arg0(arg0);
                }
                self.spawn_command_port(
                    "spawn_executable",
                    path,
                    cmd,
                    sched_home,
                    owner_pid,
                    table_cfg,
                    &opts,
                )
            }
        }
    }

    fn record_meta(
        &self,
        port: RawWord,
        name_label: String,
        os_pid: Option<u32>,
        opts: &CorePortOpenOpts,
    ) {
        let mut g = match self.metas.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.insert(
            port.0,
            PortRuntimeMeta {
                name_label,
                os_pid,
                framing: opts.framing,
                binary_mode: opts.binary_mode,
                exit_status: opts.exit_status,
                eof: opts.eof,
                parallelism: opts.parallelism,
                extra_input_bytes: 0,
                extra_input_msgs: 0,
            },
        );
    }

    /// `open_port({fd, In, Out}, Opts)`: a port over the VM's own descriptors, as
    /// the `fd` driver opens one (`sys_drivers.c` `fd_start`). `peer`'s
    /// `standard_io` connection is `{fd, 0, 1}`. Only the standard streams can be
    /// taken without `unsafe`, so `In` must be 0 and `Out` 1 or 2; any other
    /// descriptor is refused with `badarg` rather than served differently.
    fn open_fd_port(
        &self,
        input: i64,
        output: i64,
        sched_home: u16,
        owner_pid: RawWord,
        table_cfg: CoreActorPortConfig,
        opts: &CorePortOpenOpts,
    ) -> Result<RawWord, CorePortErr> {
        use std::os::fd::AsFd;
        let unsupported = || CorePortErr::Io(std::io::Error::from(ErrorKind::Unsupported));
        let reader = if opts.read {
            if input != 0 {
                return Err(unsupported());
            }
            Some(std::fs::File::from(
                std::io::stdin().as_fd().try_clone_to_owned()?,
            ))
        } else {
            None
        };
        let writer = if opts.write {
            let fd = match output {
                1 => std::io::stdout().as_fd().try_clone_to_owned()?,
                2 => std::io::stderr().as_fd().try_clone_to_owned()?,
                _ => return Err(unsupported()),
            };
            Some(std::fs::File::from(fd))
        } else {
            None
        };
        let drv = Arc::new(OsSpawnPortDriver::new(
            "fd",
            0,
            opts.write,
            self.atoms.ebadf,
            writer,
            None,
        ));
        let drv_handle = Arc::clone(&drv);
        let port = self.table.open_port(
            sched_home,
            owner_pid,
            PortDriverKind::Custom(Box::new(OsSpawnDriverRef(drv))),
            table_cfg,
            self.trap_host.as_ref(),
        )?;
        // There is no child, so no exit status; the port's name is `"In/Out"`.
        let opts = CorePortOpenOpts {
            exit_status: false,
            ..opts.clone()
        };
        let name_label = CorePortOpenName::Fd { input, output }.command();
        self.record_meta(port, name_label.clone(), None, &opts);
        let Some(reader) = reader else {
            return Ok(port);
        };
        let table = Arc::clone(&self.table);
        let trap_host = Arc::clone(&self.trap_host);
        let metas = Arc::clone(&self.metas);
        let atoms = self.atoms;
        let max_pkt_bytes = self.max_buffer_bytes;
        let meta = PortRuntimeMeta {
            name_label,
            os_pid: None,
            framing: opts.framing,
            binary_mode: opts.binary_mode,
            exit_status: false,
            eof: opts.eof,
            parallelism: opts.parallelism,
            extra_input_bytes: 0,
            extra_input_msgs: 0,
        };
        std::thread::spawn(move || {
            run_os_port_reader_loop(
                port,
                owner_pid,
                Some(reader),
                drv_handle,
                table,
                trap_host,
                metas,
                atoms,
                meta,
                max_pkt_bytes,
            );
        });
        Ok(port)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_command_port(
        &self,
        driver_name: &'static str,
        name_label: String,
        mut cmd: Command,
        sched_home: u16,
        owner_pid: RawWord,
        table_cfg: CoreActorPortConfig,
        opts: &CorePortOpenOpts,
    ) -> Result<RawWord, CorePortErr> {
        if let Some(ref cd) = opts.cd {
            cmd.current_dir(cd);
        }
        // As ERTS: a child starts from the VM's environment table, then the
        // port's `{env, ...}` option sets or (with `false`) removes entries.
        cmd.env_clear().envs(self.environment.snapshot());
        for (k, v) in &opts.env {
            match v {
                Some(val) => {
                    cmd.env(k, val);
                }
                None => {
                    cmd.env_remove(k);
                }
            }
        }

        let mut custom_stdin: Option<std::fs::File> = None;
        let mut custom_stdout: Option<std::fs::File> = None;

        if opts.use_stdio {
            if opts.write {
                cmd.stdin(Stdio::piped());
            } else {
                cmd.stdin(Stdio::null());
            }
            if opts.read {
                if opts.stderr_to_stdout {
                    #[cfg(unix)]
                    {
                        let (parent_out, child_out) =
                            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                                .map_err(std::io::Error::from)?;
                        let child_err = child_out.as_fd().try_clone_to_owned()?;
                        cmd.stdout(Stdio::null()).stderr(Stdio::null());
                        cmd.fd_mappings(vec![
                            FdMapping {
                                parent_fd: child_out,
                                child_fd: 1,
                            },
                            FdMapping {
                                parent_fd: child_err,
                                child_fd: 2,
                            },
                        ])
                        .map_err(|_| {
                            CorePortErr::Io(std::io::Error::new(
                                ErrorKind::InvalidInput,
                                "fd mapping failed",
                            ))
                        })?;
                        custom_stdout = Some(std::fs::File::from(parent_out));
                    }
                    #[cfg(not(unix))]
                    {
                        cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
                    }
                } else {
                    cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
                }
            } else {
                cmd.stdout(Stdio::null()).stderr(Stdio::inherit());
            }
        } else {
            #[cfg(unix)]
            {
                // `nouse_stdio`: the child keeps the VM's own standard streams; the port's
                // pipes are fds 3 and 4.
                cmd.stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
                let mut mappings = Vec::with_capacity(2);
                if opts.write {
                    let (child_in, parent_in) =
                        rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                            .map_err(std::io::Error::from)?;
                    mappings.push(FdMapping {
                        parent_fd: child_in,
                        child_fd: 3,
                    });
                    custom_stdin = Some(std::fs::File::from(parent_in));
                }
                if opts.read {
                    let (parent_out, child_out) =
                        rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                            .map_err(std::io::Error::from)?;
                    mappings.push(FdMapping {
                        parent_fd: child_out,
                        child_fd: 4,
                    });
                    custom_stdout = Some(std::fs::File::from(parent_out));
                }
                cmd.fd_mappings(mappings).map_err(|_| {
                    CorePortErr::Io(std::io::Error::new(
                        ErrorKind::InvalidInput,
                        "fd mapping failed",
                    ))
                })?;
            }
            #[cfg(not(unix))]
            {
                return Err(CorePortErr::BadOpt);
            }
        }

        let mut child = cmd.spawn().map_err(CorePortErr::Io)?;
        let os_pid = child.id();

        let stdin_file = if let Some(f) = custom_stdin {
            set_nonblocking_fd(&f);
            Some(f)
        } else if let Some(child_stdin) = child.stdin.take() {
            let f = std::fs::File::from(std::os::fd::OwnedFd::from(child_stdin));
            set_nonblocking_fd(&f);
            Some(f)
        } else {
            None
        };

        let stdout_file: Option<std::fs::File> = if let Some(f) = custom_stdout {
            Some(f)
        } else {
            child
                .stdout
                .take()
                .map(|s| std::fs::File::from(std::os::fd::OwnedFd::from(s)))
        };

        let drv = Arc::new(OsSpawnPortDriver::new(
            driver_name,
            os_pid,
            opts.write,
            self.atoms.ebadf,
            stdin_file,
            Some(child),
        ));
        let drv_handle = Arc::clone(&drv);
        let port = match self.table.open_port(
            sched_home,
            owner_pid,
            PortDriverKind::Custom(Box::new(OsSpawnDriverRef(drv))),
            table_cfg,
            self.trap_host.as_ref(),
        ) {
            Ok(p) => p,
            Err(err) => {
                drv_handle.close();
                return Err(err.into());
            }
        };
        let _ = drv_handle.drain.set(WriteDrain {
            port,
            table: Arc::downgrade(&self.table),
            host: Arc::downgrade(&self.trap_host),
        });
        self.record_meta(port, name_label.clone(), Some(os_pid), opts);

        let table = Arc::clone(&self.table);
        let trap_host = Arc::clone(&self.trap_host);
        let metas = Arc::clone(&self.metas);
        let atoms = self.atoms;
        let max_pkt_bytes = self.max_buffer_bytes;
        let meta = PortRuntimeMeta {
            name_label,
            os_pid: Some(os_pid),
            framing: opts.framing,
            binary_mode: opts.binary_mode,
            exit_status: opts.exit_status,
            eof: opts.eof,
            parallelism: opts.parallelism,
            extra_input_bytes: 0,
            extra_input_msgs: 0,
        };

        std::thread::spawn(move || {
            run_os_port_reader_loop(
                port,
                owner_pid,
                stdout_file,
                drv_handle,
                table,
                trap_host,
                metas,
                atoms,
                meta,
                max_pkt_bytes,
            );
        });

        Ok(port)
    }

    /// Synchronous nonblocking `port_command(Port, Data, Flags)` applying `{packet, 1|2|4}`
    /// outbound length-prefix framing when configured. `data` is `None` for iodata the
    /// caller could not flatten, which a busy port reports only once it is no longer busy.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is invalid or closed, or `data` is `None`.
    pub fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: Option<&[u8]>,
        flags: u32,
        traces: &mut dyn PortTraceSink,
    ) -> Result<PortCmdResult, CorePortErr> {
        let packet = match lock_poisoned(&self.metas).get(&port.0).map(|m| m.framing) {
            Some(CorePortFraming::Packet(width)) => width,
            _ => 0,
        };
        let result = self.in_call(traces, |host| {
            self.table
                .port_command(port, caller_pid, data, packet, flags, host)
        })?;
        self.deliver_ram_file_replies(port);
        Ok(result)
    }

    /// Delivers the replies a `ram_file_drv` command queued as `{Port, {data, Reply}}`.
    fn deliver_ram_file_replies(&self, port: RawWord) {
        let state = {
            let mut files = lock_poisoned(&self.ram_files);
            match files.get(&port.0).map(Weak::upgrade) {
                Some(Some(state)) => state,
                Some(None) => {
                    files.remove(&port.0);
                    return;
                }
                None => return,
            }
        };
        let (replies, binary_mode) = {
            let mut file = lock_poisoned(&state);
            (file.take_pending(), file.binary_mode)
        };
        if replies.is_empty() {
            return;
        }
        let probe = self.table.lookup_probe(port);
        if !probe.is_alive() {
            return;
        }
        let owner = RawWord(probe.connected_owner);
        for reply in &replies {
            deliver_ram_file_reply(
                &self.trap_host.dir,
                owner,
                port,
                reply,
                binary_mode,
                self.atoms.data,
            );
        }
    }

    /// Drains queued outbound writes when the port descriptor becomes writable.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is closed or the underlying driver returns an I/O error.
    pub fn on_io_writable(&self, port: RawWord) -> Result<usize, CorePortErr> {
        Ok(self.table.on_io_writable(port, self.trap_host.as_ref())?)
    }

    /// Terminates `port` with `reason` (`erlang:exit(Port, Reason)`).
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is invalid or already closed.
    pub fn exit_port(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        reason: &DetachedTerm,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        // `erts_deliver_port_exit`: `kill` ends the port at once as `killed`; any other
        // reason lets its driver flush queued output first.
        let dir = &self.trap_host.dir;
        self.in_call(traces, |host| {
            if reason.as_atom() == Some(dir.atom_kill) {
                let killed = DetachedTerm::immediate(RawWord::atom(dir.atom_killed));
                self.table.close_port_now(port, &killed, host)
            } else {
                self.table.exit_port(port, caller_pid, reason, host)
            }
        })?;
        if let Ok(mut g) = self.metas.lock() {
            g.remove(&port.0);
        }
        Ok(())
    }

    /// Closes a port (`erlang:port_close/1`), delivering `'EXIT'` / `'DOWN'` signals.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` does not exist or is already closing.
    pub fn close_port(&self, port: RawWord, reason_atom: u32) -> Result<(), CorePortErr> {
        self.table
            .close_port(port, reason_atom, self.trap_host.as_ref())?;
        if let Ok(mut g) = self.metas.lock() {
            g.remove(&port.0);
        }
        Ok(())
    }

    /// `erlang:port_close/1` from `caller_pid`.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` does not exist or is already closing.
    pub fn port_close(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        self.in_call(traces, |host| {
            // `port_sig_close` reports the request before the port terminates.
            self.table.trace_receive(
                port,
                caller_pid,
                || port_trace::word(RawWord::atom(port_trace::ATOM_CLOSE)),
                host,
            );
            self.table.close_port(port, self.atoms.normal, host)
        })?;
        if let Ok(mut g) = self.metas.lock() {
            g.remove(&port.0);
        }
        Ok(())
    }

    /// Closes a port via `{Owner, close}` message protocol, delivering `{Port, closed}`.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is invalid or `caller_pid` is not authorized.
    pub fn port_close_msg(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        self.in_call(traces, |host| {
            self.table
                .port_close_msg(port, caller_pid, self.atoms.normal, self.atoms.closed, host)
        })?;
        if let Ok(mut g) = self.metas.lock() {
            g.remove(&port.0);
        }
        Ok(())
    }

    /// Invokes `erlang:port_control/3`.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is closed or the driver rejects the control command.
    pub fn port_control(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        command: u32,
        data: &[u8],
        traces: &mut dyn PortTraceSink,
    ) -> Result<Vec<u8>, CorePortErr> {
        Ok(self.in_call(traces, |host| {
            self.table
                .port_control(port, caller_pid, command, data, host)
        })?)
    }

    /// Whether `erlang:port_control/3` on `port` answers a binary instead of a byte list.
    #[must_use]
    pub fn port_control_returns_binary(&self, port: RawWord) -> bool {
        self.table.port_control_returns_binary(port)
    }

    /// Whether `port`'s driver accepts `port_command(Port, Data, [force])`.
    #[must_use]
    pub fn port_supports_force(&self, port: RawWord) -> bool {
        self.table.port_supports_force(port)
    }

    /// Invokes `erlang:port_call/3`.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is closed or the driver rejects the call command.
    pub fn port_call(
        &self,
        port: RawWord,
        command: u32,
        data: &[u8],
    ) -> Result<Vec<u8>, CorePortErr> {
        Ok(self.table.port_call(port, command, data)?)
    }

    /// Returns all currently open local port handles (`erlang:ports/0`).
    pub fn live_ports(&self) -> Vec<RawWord> {
        self.table.live_ports()
    }

    /// The `{parallelism, Bool}` the port was opened with.
    #[must_use]
    pub fn port_parallelism(&self, port: RawWord) -> bool {
        self.metas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&port.0)
            .is_some_and(|m| m.parallelism)
    }

    /// Returns `(name_label, os_pid)` metadata for a live port (`port_info(Port, name | os_pid)`).
    pub fn port_name_and_os_pid(&self, port: RawWord) -> Option<(String, Option<u32>)> {
        // A closing port still answers `port_info` while it flushes.
        self.table.port_info(port)?;
        if let Ok(g) = self.metas.lock()
            && let Some(m) = g.get(&port.0)
        {
            return Some((m.name_label.clone(), m.os_pid));
        }
        let drv_name = self.table.port_driver_name(port).unwrap_or("port");
        Some((drv_name.to_owned(), None))
    }

    /// Returns `erlang:port_info/1` snapshot for `port`.
    pub fn port_info(&self, port: RawWord) -> Option<PortInfo> {
        let mut info = self.table.port_info(port)?;
        if let Ok(g) = self.metas.lock()
            && let Some(m) = g.get(&port.0)
        {
            info.input_bytes = info.input_bytes.saturating_add(m.extra_input_bytes);
            info.input_msgs = info.input_msgs.saturating_add(m.extra_input_msgs);
        }
        Some(info)
    }

    /// Stores `data` as `port`'s data cell (`erlang:port_set_data/2`).
    ///
    /// Returns `false`, leaving the cell alone, when `port` is not a live port.
    pub fn set_port_data(&self, port: RawWord, data: DetachedTerm) -> bool {
        if self.table.port_info(port).is_none() {
            return false;
        }
        let mut cells = self.data.lock().unwrap_or_else(|e| e.into_inner());
        // Keep the table from outliving its ports: drop the cells of closed ports
        // once the table is larger than the set of live ports could explain.
        if cells.len() >= 64 && cells.len() >= 2 * self.live_ports().len().max(1) {
            cells.retain(|&word, _| self.table.port_info(RawWord(word)).is_some());
        }
        cells.insert(port.0, data);
        true
    }

    /// Runs `read` on `port`'s data cell (`erlang:port_get_data/1`): `Some` with
    /// the stored term, or `None` when none was stored. Returns `None` without
    /// calling `read` when `port` is not a live port.
    pub fn with_port_data<R>(
        &self,
        port: RawWord,
        read: impl FnOnce(Option<&DetachedTerm>) -> R,
    ) -> Option<R> {
        self.table.port_info(port)?;
        let cells = self.data.lock().unwrap_or_else(|e| e.into_inner());
        Some(read(cells.get(&port.0)))
    }

    /// Transfers port ownership (`erlang:port_connect/2`).
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is closed or the target pid is invalid.
    pub fn connect_owner(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner_pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        Ok(self.in_call(traces, |host| {
            self.table
                .connect_owner(port, caller_pid, new_owner_pid, host)
        })?)
    }

    /// `Port ! {Owner, {connect, NewOwner}}`: only the connected process may hand
    /// the port on; it is answered `{Port, connected}` and nobody is linked.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is closed, `caller_pid` is not its
    /// connected process, or the new owner is not a local pid.
    pub fn port_connect_msg(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner_pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        Ok(self.in_call(traces, |host| {
            self.table
                .port_connect_msg(port, caller_pid, new_owner_pid, self.atoms.connected, host)
        })?)
    }

    /// Links `pid` and `port` (`erlang:link/1`).
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is invalid or closed.
    pub fn link_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        Ok(self.in_call(traces, |host| self.table.link_port(port, pid, host))?)
    }

    /// Unlinks `pid` and `port` (`erlang:unlink/1`).
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` is invalid or closed.
    pub fn unlink_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), CorePortErr> {
        Ok(self.in_call(traces, |host| self.table.unlink_port(port, pid, host))?)
    }

    /// Monitors `port` (`erlang:monitor(port, Port)`); `name` is the registered name
    /// monitored by, or `0`.
    pub fn monitor_port(
        &self,
        port: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        name: u32,
    ) -> bool {
        self.table
            .monitor_port(port, watcher_pid, mon_ref_id, name, self.trap_host.as_ref())
    }

    /// Demonitors `port`.
    pub fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.table.demonitor_port(port, watcher_pid, mon_ref_id)
    }

    /// Closes the ports linked to the exited `dead_pid` and returns the notices they owe their
    /// links, monitors and busy waiters, for [`Self::deliver_port_notices`].
    pub fn close_ports_of_exited(
        &self,
        dead_pid: RawWord,
        reason: &DetachedTerm,
    ) -> Vec<PortNotice> {
        let deferred = DeferredIoTrapHost::new(self.trap_host.as_ref());
        let closed_count = self
            .table
            .on_linked_process_exit(dead_pid, reason, &deferred);
        if closed_count > 0
            && let Ok(mut g) = self.metas.lock()
        {
            g.retain(|&raw, _| self.table.lookup_probe(RawWord(raw)).is_alive());
        }
        deferred.into_notices()
    }

    /// Tells the drivers that monitor `pid` that it exited (`driver_monitor_process`).
    pub fn on_process_exit(&self, pid: RawWord) {
        self.inet.on_process_exit(pid);
    }

    /// Propagates a linked process termination across open ports and sends their notices.
    pub fn on_linked_process_exit(&self, dead_pid: RawWord, reason: &DetachedTerm) -> usize {
        let closed_count =
            self.table
                .on_linked_process_exit(dead_pid, reason, self.trap_host.as_ref());
        if closed_count > 0
            && let Ok(mut g) = self.metas.lock()
        {
            g.retain(|&raw, _| self.table.lookup_probe(RawWord(raw)).is_alive());
        }
        closed_count
    }

    /// Sends notices held by [`Self::close_ports_of_exited`].
    pub fn deliver_port_notices(&self, notices: Vec<PortNotice>) {
        deliver_port_notices(self.trap_host.as_ref(), notices);
    }
}

struct OsSpawnDriverRef(Arc<OsSpawnPortDriver>);

impl PortDriver for OsSpawnDriverRef {
    fn driver_name(&self) -> &'static str {
        self.0.driver_name()
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        let outcome = self.0.try_write_now(data);
        if matches!(
            outcome,
            SyncWriteOutcome::WouldBlock | SyncWriteOutcome::Partial { .. }
        ) {
            self.0.request_drain();
        }
        outcome
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.control(command, data)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.call(command, data)
    }

    fn close(&self) {
        self.0.close();
    }
}

#[cfg(unix)]
fn set_nonblocking_fd(file: &std::fs::File) {
    if let Ok(flags) = rustix::fs::fcntl_getfl(file) {
        let _ = rustix::fs::fcntl_setfl(file, flags | rustix::fs::OFlags::NONBLOCK);
    }
}

#[cfg(not(unix))]
fn set_nonblocking_fd(_file: &std::fs::File) {}

/// Whether `file` became writable (or reports an error) within `timeout`.
#[cfg(unix)]
fn poll_writable(file: &std::fs::File, timeout: std::time::Duration) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: i64::from(timeout.subsec_nanos()),
    };
    let mut fds = [PollFd::new(file, PollFlags::OUT)];
    poll(&mut fds, Some(&timeout)).is_ok_and(|n| n > 0)
}

#[cfg(not(unix))]
fn poll_writable(_file: &std::fs::File, timeout: std::time::Duration) -> bool {
    std::thread::sleep(timeout);
    true
}

fn exit_status_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    if let Some(sig) = status.signal() {
        return 128 + sig;
    }
    -1
}

#[allow(clippy::too_many_arguments)]
fn run_os_port_reader_loop(
    port: RawWord,
    initial_owner: RawWord,
    stdout_opt: Option<std::fs::File>,
    driver: Arc<OsSpawnPortDriver>,
    table: Arc<PortTable>,
    trap_host: Arc<DirectoryIoTrapHost>,
    metas: Arc<Mutex<HashMap<u64, PortRuntimeMeta>>>,
    atoms: CorePortAtoms,
    meta: PortRuntimeMeta,
    max_packet_bytes: usize,
) {
    let Some(mut stdout) = stdout_opt else {
        // `[out]`-only port (`opts.read == false`): keep port alive while child runs!
        let exit_opt = driver.wait_for_natural_exit();
        if driver.closed.load(Ordering::Acquire) || !table.lookup_probe(port).is_alive() {
            if let Ok(mut g) = metas.lock() {
                g.remove(&port.0);
            }
            return;
        }
        if meta.exit_status {
            let code = exit_opt.map(exit_status_code).unwrap_or(-1);
            let owner = current_port_owner(&table, port, initial_owner);
            deliver_exit_status(&table, &trap_host, owner, port, code, atoms.exit_status);
        }
        if table.lookup_probe(port).is_alive() && !meta.eof {
            let _ = table.close_port(port, atoms.normal, trap_host.as_ref());
            if let Ok(mut g) = metas.lock() {
                g.remove(&port.0);
            }
        }
        return;
    };

    let mut framer = CorePortFramer::with_max_packet_bytes(meta.framing, max_packet_bytes);
    let mut buf = [0u8; 8192];
    let mut framing_err = false;

    loop {
        match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                trap_host.dir.statistics.record_io_input(n);
                if driver.closed.load(Ordering::Acquire) {
                    break;
                }
                let Some(chunk) = buf.get(..n) else {
                    break;
                };
                match framer.push_bytes(chunk) {
                    Ok(items) => {
                        for item in items {
                            let owner = current_port_owner(&table, port, initial_owner);
                            deliver_framed_item(
                                &table,
                                &trap_host,
                                &metas,
                                owner,
                                port,
                                item,
                                meta.binary_mode,
                                &atoms,
                            );
                        }
                    }
                    Err(_) => {
                        framing_err = true;
                        break;
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    if framing_err {
        driver.release_to_reaper();
        let _ = table.close_port(port, atoms.ebadf, trap_host.as_ref());
        if let Ok(mut g) = metas.lock() {
            g.remove(&port.0);
        }
        return;
    }

    if driver.closed.load(Ordering::Acquire) || !table.lookup_probe(port).is_alive() {
        driver.release_to_reaper();
        if let Ok(mut g) = metas.lock() {
            g.remove(&port.0);
        }
        return;
    }

    // `driver_report_exit` precedes `driver_failure_eof`, which flushes the partial line
    // buffer before `eof` or the port's normal exit (`sys_drivers.c` `port_inp_failure`,
    // `io.c` `driver_failure_term`).
    if meta.exit_status {
        let code = driver
            .wait_for_natural_exit()
            .map(exit_status_code)
            .unwrap_or(-1);
        if !driver.closed.load(Ordering::Acquire) && table.lookup_probe(port).is_alive() {
            let owner = current_port_owner(&table, port, initial_owner);
            deliver_exit_status(&table, &trap_host, owner, port, code, atoms.exit_status);
        }
    }

    for item in framer.flush_eof() {
        if !table.lookup_probe(port).is_alive() {
            break;
        }
        let owner = current_port_owner(&table, port, initial_owner);
        deliver_framed_item(
            &table,
            &trap_host,
            &metas,
            owner,
            port,
            item,
            meta.binary_mode,
            &atoms,
        );
    }

    if !driver.closed.load(Ordering::Acquire) && table.lookup_probe(port).is_alive() {
        if meta.eof {
            let owner = current_port_owner(&table, port, initial_owner);
            table.trace_send(
                port,
                owner,
                || {
                    port_trace::tuple_term(&[
                        port_trace::word(port),
                        port_trace::word(RawWord::atom(atoms.eof)),
                    ])
                },
                trap_host.as_ref(),
            );
            trap_host.deliver_port_status(owner, port, atoms.eof);
            if !meta.exit_status {
                let _ = driver.wait_for_natural_exit();
            }
        } else {
            // End of output closes a port without `eof` at once, even while the child runs.
            driver.release_to_reaper();
            let _ = table.close_port(port, atoms.normal, trap_host.as_ref());
            if let Ok(mut g) = metas.lock() {
                g.remove(&port.0);
            }
        }
    }
}

#[inline]
fn current_port_owner(table: &PortTable, port: RawWord, fallback: RawWord) -> RawWord {
    let probe = table.lookup_probe(port);
    if probe.is_alive() {
        RawWord(probe.connected_owner)
    } else {
        fallback
    }
}

fn record_extra_input(
    metas: &Mutex<HashMap<u64, PortRuntimeMeta>>,
    port: RawWord,
    byte_len: usize,
) {
    if let Ok(mut g) = metas.lock()
        && let Some(m) = g.get_mut(&port.0)
    {
        m.extra_input_bytes = m.extra_input_bytes.saturating_add(byte_len as u64);
        m.extra_input_msgs = m.extra_input_msgs.saturating_add(1);
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_framed_item(
    table: &PortTable,
    trap_host: &DirectoryIoTrapHost,
    metas: &Mutex<HashMap<u64, PortRuntimeMeta>>,
    owner: RawWord,
    port: RawWord,
    item: FramedInboundItem,
    binary_mode: bool,
    atoms: &CorePortAtoms,
) {
    match item {
        FramedInboundItem::Data(bytes) => {
            if binary_mode {
                let _ = table.push_inbound_packet(port, &bytes, trap_host);
            } else {
                record_extra_input(metas, port, bytes.len());
                deliver_port_data_list(table, trap_host, owner, port, &bytes, atoms.data);
            }
        }
        FramedInboundItem::Line { eol, bytes } => {
            record_extra_input(metas, port, bytes.len());
            deliver_port_line_data(
                table,
                trap_host,
                owner,
                port,
                eol,
                &bytes,
                binary_mode,
                atoms,
            );
        }
    }
}

fn deliver_exit_status(
    table: &PortTable,
    trap_host: &DirectoryIoTrapHost,
    owner: RawWord,
    port: RawWord,
    code: i32,
    exit_status_atom: u32,
) {
    let mut words = Vec::with_capacity_in(6, OriginAlloc::new());
    words.push(RawWord::tuple_header(2));
    words.push(RawWord::atom(exit_status_atom));
    words.push(RawWord::small(i64::from(code)));
    let inner = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0);
    let outer_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(port);
    words.push(inner);
    let msg = DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins: Vec::new_in(OriginAlloc::new()),
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
        custody: SlabCustody::default(),
    });
    send_from_port(table, trap_host, owner, port, msg);
}

/// Linked-in `ram_file_drv`: runs each `port_command/2` payload as a driver command.
///
/// The replies queue on the shared [`RamFilePort`]; [`CorePortHost::port_command`] delivers
/// them to the owner right after the command returns.
struct RamFileDriver {
    state: Arc<Mutex<RamFilePort>>,
}

impl PortDriver for RamFileDriver {
    fn driver_name(&self) -> &'static str {
        "ram_file_drv"
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        lock_poisoned(&self.state).command(data);
        SyncWriteOutcome::Completed
    }

    // `ram_file_drv` registers no `control` or `call` callback, so OTP raises `badarg`.
    fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(1)
    }

    fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(1)
    }

    fn close(&self) {}
}

fn lock_poisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Delivers one `ram_file_drv` reply as `{Port, {data, [Head... | Tail]}}`.
///
/// The head bytes are always list elements. The data tail is a binary in binary mode (an
/// improper list, as `driver_output_binary` builds) and ordinary list elements otherwise.
fn deliver_ram_file_reply(
    dir: &PidSlotDirectory,
    owner: RawWord,
    port: RawWord,
    reply: &RamReply,
    binary_mode: bool,
    data_atom: u32,
) {
    let mut words = Vec::with_capacity_in(reply.head.len() * 2 + 12, OriginAlloc::new());
    let mut shared_bins = Vec::new_in(OriginAlloc::new());
    let tail_word = match &reply.binary_tail {
        None => RawWord::NIL,
        Some(bytes) if binary_mode => {
            if bytes.len() <= 64 {
                let idx = words.len();
                words.push(RawWord::heap_bin_header(bytes.len()));
                pack_bytes_le_into_proc_vec(&mut words, bytes);
                RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
            } else {
                let bin_id = shared_bins.len() as u64;
                shared_bins.push(Arc::new(alloc_tracked_bin_box(bytes)));
                let idx = words.len();
                words.push(RawWord::refc_bin_header(bytes.len()));
                words.push(RawWord(bin_id));
                RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
            }
        }
        Some(bytes) => build_byte_list_in_slab(&mut words, bytes),
    };
    let head = reply.head.as_slice();
    let list_word = if head.is_empty() {
        tail_word
    } else {
        let base = words.len();
        for (i, &b) in head.iter().enumerate() {
            words.push(RawWord::small(i64::from(b)));
            let next = if i + 1 < head.len() {
                RawWord::direct(TAG_CONS, SPACE_DETACHED, base + (i + 1) * 2)
            } else {
                tail_word
            };
            words.push(next);
        }
        RawWord::direct(TAG_CONS, SPACE_DETACHED, base)
    };
    let inner_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(RawWord::atom(data_atom));
    words.push(list_word);
    let inner = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, inner_idx);
    let outer_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(port);
    words.push(inner);
    let payload = DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins,
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
        custody: SlabCustody::default(),
    });
    let _ = dir.send_signal(
        owner,
        SignalEnvelope::Message {
            from: port,
            payload,
        },
    );
}

fn deliver_port_data_list(
    table: &PortTable,
    host: &DirectoryIoTrapHost,
    owner: RawWord,
    port: RawWord,
    bytes: &[u8],
    data_atom: u32,
) {
    let mut words = Vec::with_capacity_in(bytes.len() * 2 + 6, OriginAlloc::new());
    let list_w = build_byte_list_in_slab(&mut words, bytes);
    let inner_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(RawWord::atom(data_atom));
    words.push(list_w);
    let inner = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, inner_idx);
    let outer_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(port);
    words.push(inner);
    let payload = DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins: Vec::new_in(OriginAlloc::new()),
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
        custody: SlabCustody::default(),
    });
    send_from_port(table, host, owner, port, payload);
}

#[allow(clippy::too_many_arguments)]
fn deliver_port_line_data(
    table: &PortTable,
    host: &DirectoryIoTrapHost,
    owner: RawWord,
    port: RawWord,
    eol: bool,
    bytes: &[u8],
    binary_mode: bool,
    atoms: &CorePortAtoms,
) {
    let mut words = Vec::with_capacity_in(16, OriginAlloc::new());
    let mut shared_bins = Vec::new_in(OriginAlloc::new());
    let val_w = if binary_mode {
        if bytes.len() <= 64 {
            let idx = words.len();
            words.push(RawWord::heap_bin_header(bytes.len()));
            pack_bytes_le_into_proc_vec(&mut words, bytes);
            RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
        } else {
            let bin_id = shared_bins.len() as u64;
            shared_bins.push(Arc::new(alloc_tracked_bin_box(bytes)));
            let idx = words.len();
            words.push(RawWord::refc_bin_header(bytes.len()));
            words.push(RawWord(bin_id));
            RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
        }
    } else {
        build_byte_list_in_slab(&mut words, bytes)
    };
    let eol_atom = if eol { atoms.eol } else { atoms.noeol };
    let line_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(RawWord::atom(eol_atom));
    words.push(val_w);
    let line_tup = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, line_idx);

    let data_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(RawWord::atom(atoms.data));
    words.push(line_tup);
    let data_tup = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, data_idx);

    let outer_idx = words.len();
    words.push(RawWord::tuple_header(2));
    words.push(port);
    words.push(data_tup);
    let payload = DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins,
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
        custody: SlabCustody::default(),
    });
    send_from_port(table, host, owner, port, payload);
}

/// Sends inbound data `payload` from `port` to `owner`, reporting it to the
/// port's `send` tracers.
fn send_from_port(
    table: &PortTable,
    host: &DirectoryIoTrapHost,
    owner: RawWord,
    port: RawWord,
    payload: DetachedTerm,
) {
    table.trace_data(port, owner, || payload.clone(), host);
    let _ = host.dir.send_signal(
        owner,
        SignalEnvelope::Message {
            from: port,
            payload,
        },
    );
}

fn build_byte_list_in_slab(
    words: &mut Vec<RawWord, OriginAlloc<Processes>>,
    bytes: &[u8],
) -> RawWord {
    if bytes.is_empty() {
        return RawWord::NIL;
    }
    let base = words.len();
    for (i, &b) in bytes.iter().enumerate() {
        words.push(RawWord::small(i64::from(b)));
        let tail = if i + 1 < bytes.len() {
            RawWord::direct(TAG_CONS, SPACE_DETACHED, base + (i + 1) * 2)
        } else {
            RawWord::NIL
        };
        words.push(tail);
    }
    RawWord::direct(TAG_CONS, SPACE_DETACHED, base)
}

// ============================================================================
// Zero-AST `RawWordSource` Parser for `open_port({spawn | spawn_executable, ...}, Opts)`
// ============================================================================

#[inline]
fn is_cons_word(w: RawWord) -> bool {
    w.tag() == TAG_CONS || matches!(w.as_overflow_ref(), Some((TAG_CONS, _)))
}

#[inline]
fn is_boxed_word(w: RawWord) -> bool {
    w.tag() == TAG_BOXED || matches!(w.as_overflow_ref(), Some((TAG_BOXED, _)))
}

/// Parses `open_port(PortName, PortSettings)` directly from `RawWordSource` (`0` AST).
///
/// # Errors
/// Returns [`CorePortErr`] if the port name or any option entry is malformed.
pub fn parse_core_open_port_args(
    src: &impl RawWordSource,
    name_word: RawWord,
    opts_word: RawWord,
    atoms: &AtomTable,
    port_atoms: &CorePortAtoms,
) -> Result<(CorePortOpenName, CorePortOpenOpts), CorePortErr> {
    let mut opts = CorePortOpenOpts::default();
    let mut line_set = false;
    let mut packet_set = false;
    let mut saw_read = false;
    let mut saw_write = false;
    let mut saw_argv = false;

    let mut cur = opts_word;
    while is_cons_word(cur) {
        let pair = src
            .read_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(CorePortErr::BadOpt)?;
        let item = pair[0];
        cur = pair[1];
        if let Some(a) = item.as_atom() {
            if a == port_atoms.binary {
                opts.binary_mode = true;
            } else if a == port_atoms.list {
                opts.binary_mode = false;
            } else if a == port_atoms.eof {
                opts.eof = true;
            } else if a == port_atoms.exit_status {
                opts.exit_status = true;
            } else if a == port_atoms.line {
                opts.framing = CorePortFraming::Line(512);
                line_set = true;
            } else if a == port_atoms.stream {
                opts.framing = CorePortFraming::Stream;
            } else if a == port_atoms.in_atom {
                saw_read = true;
            } else if a == port_atoms.out_atom {
                saw_write = true;
            } else if a == port_atoms.stderr_to_stdout {
                opts.stderr_to_stdout = true;
            } else if a == port_atoms.use_stdio {
                opts.use_stdio = true;
            } else if a == port_atoms.nouse_stdio {
                opts.use_stdio = false;
            } else if a == port_atoms.hide || a == port_atoms.overlapped_io {
                // Accepted no-op compatibility flags in OTP `open_port/2`.
            } else {
                return Err(CorePortErr::BadOpt);
            }
        } else if let Some(elems) = read_tuple_elems(src, item)
            && elems.len() == 2
            && let Some(key) = elems[0].as_atom()
        {
            let val = elems[1];
            if key == port_atoms.packet {
                let Some(n) = val.as_small() else {
                    return Err(CorePortErr::BadOpt);
                };
                match n {
                    1 | 2 | 4 => opts.framing = CorePortFraming::Packet(n as u8),
                    _ => return Err(CorePortErr::BadOpt),
                }
                packet_set = true;
            } else if key == port_atoms.line {
                let Some(n) = val.as_small() else {
                    return Err(CorePortErr::BadOpt);
                };
                let max = usize::try_from(n)
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or(CorePortErr::BadOpt)?;
                opts.framing = CorePortFraming::Line(max);
                line_set = true;
            } else if key == port_atoms.cd {
                opts.cd = Some(read_raw_string(src, val).ok_or(CorePortErr::BadOpt)?);
            } else if key == port_atoms.arg0 {
                saw_argv = true;
                opts.arg0 = Some(read_raw_string(src, val).ok_or(CorePortErr::BadOpt)?);
            } else if key == port_atoms.args {
                saw_argv = true;
                opts.args = read_raw_string_list(src, val).ok_or(CorePortErr::BadOpt)?;
            } else if key == port_atoms.env {
                opts.env = read_raw_env_list(src, val, port_atoms).ok_or(CorePortErr::BadOpt)?;
            } else if key == port_atoms.busy_limits_port {
                if val.as_atom() == Some(port_atoms.disabled) {
                    opts.high_watermark = usize::MAX / 2;
                    opts.low_watermark = usize::MAX / 4;
                } else if let Some(pair_lims) = read_tuple_elems(src, val)
                    && pair_lims.len() == 2
                {
                    let lo = read_raw_usize(src, pair_lims[0]).ok_or(CorePortErr::BadOpt)?;
                    let hi = read_raw_usize(src, pair_lims[1]).ok_or(CorePortErr::BadOpt)?;
                    // `ERL_DRV_BUSY_MSGQ_LIM_MAX` is one below the all-ones `disabled`
                    // sentinel, so the sentinel itself is out of range.
                    if lo == 0 || hi == 0 || lo == usize::MAX || hi == usize::MAX {
                        return Err(CorePortErr::BadOpt);
                    }
                    // OTP 29.0.5 clamps `Low` to `High` when `Low > High`.
                    opts.high_watermark = hi;
                    opts.low_watermark = lo.min(hi);
                } else {
                    return Err(CorePortErr::BadOpt);
                }
            } else if key == port_atoms.busy_limits_msgq {
                if val.as_atom() != Some(port_atoms.disabled) {
                    let Some(pair_lims) = read_tuple_elems(src, val) else {
                        return Err(CorePortErr::BadOpt);
                    };
                    if pair_lims.len() != 2 {
                        return Err(CorePortErr::BadOpt);
                    }
                    let lo = read_raw_usize(src, pair_lims[0]).ok_or(CorePortErr::BadOpt)?;
                    let hi = read_raw_usize(src, pair_lims[1]).ok_or(CorePortErr::BadOpt)?;
                    // `ERL_DRV_BUSY_MSGQ_LIM_MAX` is one below the all-ones `disabled`
                    // sentinel, so the sentinel itself is out of range.
                    if lo == 0 || hi == 0 || lo == usize::MAX || hi == usize::MAX {
                        return Err(CorePortErr::BadOpt);
                    }
                }
            } else if key == port_atoms.parallelism {
                opts.parallelism = match val.as_atom() {
                    Some(ATOM_TRUE) => true,
                    Some(ATOM_FALSE) => false,
                    _ => return Err(CorePortErr::BadOpt),
                };
            } else {
                return Err(CorePortErr::BadOpt);
            }
        } else {
            return Err(CorePortErr::BadOpt);
        }
    }
    if cur != RawWord::NIL {
        return Err(CorePortErr::BadOpt);
    }
    if (line_set && packet_set) || (opts.stderr_to_stdout && !opts.use_stdio) {
        return Err(CorePortErr::BadOpt);
    }
    match (saw_read, saw_write) {
        (true, false) => {
            opts.read = true;
            opts.write = false;
        }
        (false, true) => {
            opts.read = false;
            opts.write = true;
        }
        _ => {
            opts.read = true;
            opts.write = true;
        }
    }

    let name_elems = read_tuple_elems(src, name_word).ok_or(CorePortErr::BadArg)?;
    if let [kind, input, output] = name_elems
        && kind.as_atom() == Some(port_atoms.fd)
    {
        let (Some(input), Some(output)) = (input.as_small(), output.as_small()) else {
            return Err(CorePortErr::BadArg);
        };
        if saw_argv {
            return Err(CorePortErr::BadArg);
        }
        return Ok((CorePortOpenName::Fd { input, output }, opts));
    }
    if name_elems.len() != 2 {
        return Err(CorePortErr::BadArg);
    }
    let kind_atom = name_elems[0].as_atom().ok_or(CorePortErr::BadArg)?;
    let cmd_str = read_raw_string(src, name_elems[1]).ok_or(CorePortErr::BadArg)?;
    let name = if kind_atom == port_atoms.spawn {
        if saw_argv {
            return Err(CorePortErr::BadArg);
        }
        // A `{spawn, Command}` whose first word names a linked-in driver opens that driver.
        resolve_linked_in_driver(&cmd_str).unwrap_or(CorePortOpenName::Spawn(cmd_str))
    } else if kind_atom == port_atoms.spawn_executable {
        CorePortOpenName::SpawnExecutable(cmd_str)
    } else if kind_atom == port_atoms.spawn_driver {
        if saw_argv {
            return Err(CorePortErr::BadArg);
        }
        // `{spawn_driver, Name}` opens only a loaded driver; with none of that name
        // `erts_open_driver` fails with `BADARG` (`erts/emulator/beam/io.c:580-627`).
        // The VM's loaded drivers are its linked-in ones.
        resolve_linked_in_driver(&cmd_str).ok_or(CorePortErr::BadArg)?
    } else {
        let _ = atoms;
        return Err(CorePortErr::BadArg);
    };
    Ok((name, opts))
}

/// The linked-in driver an `open_port` command names, as OTP's driver lookup does: the
/// command's first space-delimited word is the driver name and the whole command is
/// passed to the driver's start callback. `None` means no such driver is linked in.
fn resolve_linked_in_driver(command: &str) -> Option<CorePortOpenName> {
    match command.split(' ').next()? {
        "ram_file_drv" => Some(CorePortOpenName::RamFile(command.to_owned())),
        "trace_ip_drv" => Some(CorePortOpenName::TraceIp(command.to_owned())),
        "trace_file_drv" => Some(CorePortOpenName::TraceFile(command.to_owned())),
        "tcp_inet" => Some(CorePortOpenName::Inet(InetProto::Tcp, command.to_owned())),
        "udp_inet" => Some(CorePortOpenName::Inet(InetProto::Udp, command.to_owned())),
        _ => None,
    }
}

fn read_tuple_elems(src: &impl RawWordSource, w: RawWord) -> Option<&[RawWord]> {
    if w == RawWord::EMPTY_TUPLE {
        return Some(&[]);
    }
    let tail = src.read_tail(w, TAG_TUPLE)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    let arity = RawWord::header_payload(hdr);
    tail.get(1..1 + arity)
}

fn unpack_heap_bin_bytes(tail: &[RawWord], len: usize) -> Option<Vec<u8>> {
    let data_words = len.div_ceil(8);
    let words = tail.get(1..1 + data_words)?;
    let mut bytes = Vec::with_capacity(len);
    let mut rem = len;
    for w in words {
        let take = rem.min(8);
        let le = w.0.to_le_bytes();
        if let Some(s) = le.get(..take) {
            bytes.extend_from_slice(s);
        }
        rem -= take;
    }
    Some(bytes)
}

fn read_raw_string(src: &impl RawWordSource, mut cur: RawWord) -> Option<String> {
    if is_boxed_word(cur) {
        let tail = src.read_tail(cur, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let len = RawWord::header_payload(hdr);
                let bytes = unpack_heap_bin_bytes(tail, len)?;
                return String::from_utf8(bytes).ok();
            }
            HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = tail.get(1)?.0 as u32;
                let s = src.read_bin_slice(bin_id, len)?;
                return core::str::from_utf8(s).ok().map(str::to_owned);
            }
            HDR_SUB_BIN => {
                let sub = tail.first_chunk::<4>()?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem != 0 || bit_off_rem != 0 {
                    return None;
                }
                let orig = sub[1];
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                let end = byte_off.checked_add(byte_len)?;
                let orig_tail = src.read_tail(orig, TAG_BOXED)?;
                let orig_hdr = orig_tail.first()?.0;
                return match orig_hdr & HDR_SUBTAG_MASK {
                    HDR_HEAP_BIN => {
                        let total = RawWord::header_payload(orig_hdr);
                        let bytes = unpack_heap_bin_bytes(orig_tail, total)?;
                        core::str::from_utf8(bytes.get(byte_off..end)?)
                            .ok()
                            .map(str::to_owned)
                    }
                    HDR_REFC_BIN => {
                        let total = RawWord::header_payload(orig_hdr);
                        let bin_id = orig_tail.get(1)?.0 as u32;
                        let slice = src.read_bin_slice(bin_id, total)?;
                        core::str::from_utf8(slice.get(byte_off..end)?)
                            .ok()
                            .map(str::to_owned)
                    }
                    _ => None,
                };
            }
            _ => return None,
        }
    }
    let mut out = String::new();
    while is_cons_word(cur) {
        let pair = src.read_tail(cur, TAG_CONS)?.get(..2)?;
        let ch_i = pair[0].as_small()?;
        let ch_u = u32::try_from(ch_i).ok()?;
        out.push(char::from_u32(ch_u)?);
        cur = pair[1];
    }
    (cur == RawWord::NIL).then_some(out)
}

fn read_raw_string_list(src: &impl RawWordSource, mut cur: RawWord) -> Option<Vec<String>> {
    let mut out = Vec::new();
    while is_cons_word(cur) {
        let pair = src.read_tail(cur, TAG_CONS)?.get(..2)?;
        out.push(read_raw_string(src, pair[0])?);
        cur = pair[1];
    }
    (cur == RawWord::NIL).then_some(out)
}

fn read_raw_env_list(
    src: &impl RawWordSource,
    mut cur: RawWord,
    _atoms: &CorePortAtoms,
) -> Option<Vec<(String, Option<String>)>> {
    let mut out = Vec::new();
    while is_cons_word(cur) {
        let pair = src.read_tail(cur, TAG_CONS)?.get(..2)?;
        let elems = read_tuple_elems(src, pair[0])?;
        if elems.len() != 2 {
            return None;
        }
        let key = read_raw_string(src, elems[0])?;
        let val = if elems[1].as_atom() == Some(ATOM_FALSE) {
            None
        } else if elems[1].as_atom().is_some() {
            return None;
        } else {
            Some(read_raw_string(src, elems[1])?)
        };
        out.push((key, val));
        cur = pair[1];
    }
    (cur == RawWord::NIL).then_some(out)
}

fn read_raw_usize(src: &impl RawWordSource, w: RawWord) -> Option<usize> {
    if let Some(s) = w.as_small() {
        return usize::try_from(s).ok();
    }
    let tail = src.read_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT
        || RawWord::big_int_is_negative(hdr)
        || RawWord::header_payload(hdr) != 1
    {
        return None;
    }
    usize::try_from(tail.get(1)?.0).ok()
}
