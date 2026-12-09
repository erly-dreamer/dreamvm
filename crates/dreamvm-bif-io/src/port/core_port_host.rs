#![forbid(unsafe_code)]

//! Port host bridging OS subprocesses (`{spawn, Cmd}`, `{spawn_executable, Path}`)
//! and socket/pipe drivers directly onto `dreamvm_core_actor::io_port_driver`
//! (`PortTable`, synchronous nonblocking `port_command`, `DirectoryIoTrapHost`,
//! `{Port, {data, ...}}`, `{Port, {exit_status, Code}}`, `{Port, eof}`, `{Port, closed}`,
//! `port_control`, `port_call`, `port_info`).

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[cfg(unix)]
use command_fds::{CommandFdExt, FdMapping};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use crate::net::FdCustodyTable;
use crate::port::inet::{CodeServerSource, InetHost, InetProto};
use crate::port::ram_file::{RamFilePort, RamReply};
use crate::port::trace_file::{TraceFileDriver, TraceFileStartError};
use crate::port::trace_ip::TraceIpDriver;
use dreamvm_core_actor::io_port_driver::{
    ActiveMode, DEFAULT_HIGH_WATERMARK, DEFAULT_LOW_WATERMARK, DeferredIoTrapHost,
    DirectoryIoTrapHost, IoTrapHost, LastWords, PortAtomIds, PortCmdResult,
    PortConfig as CoreActorPortConfig, PortControlStart, PortDriver, PortDriverKind, PortError,
    PortInfo, PortNotice, PortPacketFormat, PortProbeResult, PortTable, SyncWriteOutcome,
    deliver_port_notices,
};
use dreamvm_core_actor::kernel::{
    DetachedTerm, PidSlotDirectory, ProcessSlab, SignalEnvelope, SlabCustody,
};
use dreamvm_core_actor::port_trace::{
    self, AlreadyTraced, PortTraceEvent, PortTraceSink, PortTracer, TraceCollector,
};
use dreamvm_core_heap::etf_wire::{RawWordSource, ScalarPair, read_bitstring};
use dreamvm_core_heap::origin_alloc::{OriginAlloc, Processes};
use dreamvm_core_heap::region::{alloc_tracked_bin_box, pack_bytes_le_into_proc_vec};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_NORMAL, ATOM_TRUE, AtomTable, HDR_BIG_INT, HDR_SUBTAG_MASK, HDR_TUPLE,
    RawWord, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_resources::env_store::EnvStore;
use dreamvm_resources::vm_settings::NativeNameEncoding;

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
    /// `"enomem"`
    pub enomem: u32,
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
            enomem: atoms.intern("enomem"),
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
    /// `{spawn, Cmd}` executed via `/bin/sh -c <Cmd>`. Like every program name
    /// and argument, the command is the bytes the OS receives: a binary as given,
    /// a character list UTF-8 encoded (`erts_convert_filename_to_encoding`).
    Spawn(Vec<u8>),
    /// `{spawn_executable, Path}` executed directly without shell interpolation.
    SpawnExecutable(Vec<u8>),
    /// `{fd, In, Out}`: the VM's own inherited descriptors, with no child process.
    Fd {
        /// The descriptor the port reads.
        input: i64,
        /// The descriptor `port_command` writes.
        output: i64,
    },
    /// Linked-in in-memory file driver (`ram_file_drv`), backing `file:open(Data, [ram, ...])`.
    /// Carries the full open command, which is also the port's `name`.
    RamFile(Vec<u8>),
    /// Linked-in `runtime_tools` trace port (`trace_ip_drv`), backing `dbg:trace_port(ip, _)`.
    /// Carries the full open command (`"trace_ip_drv <Port> <QueueSize> <Flags>"`).
    TraceIp(Vec<u8>),
    /// Linked-in `runtime_tools` trace file (`trace_file_drv`), backing
    /// `dbg:trace_port(file, _)`, with the full open command.
    TraceFile(Vec<u8>),
    /// Linked-in classic socket driver (`tcp_inet` / `udp_inet`), backing `prim_inet`,
    /// with the full open command.
    Inet(InetProto, Vec<u8>),
}

impl CorePortOpenName {
    /// The port's `name`: the bytes of the command it was opened with, or
    /// `"In/Out"` for an `{fd, In, Out}` port.
    #[must_use]
    pub fn command(&self) -> Vec<u8> {
        match self {
            Self::Spawn(c)
            | Self::SpawnExecutable(c)
            | Self::RamFile(c)
            | Self::TraceIp(c)
            | Self::TraceFile(c)
            | Self::Inet(_, c) => c.clone(),
            Self::Fd { input, output } => format!("{input}/{output}").into_bytes(),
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
    /// Environment overrides (`None` clears the variable), as raw OS bytes.
    pub env: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    /// Working directory (`{cd, Dir}`), as the bytes the OS receives.
    pub cd: Option<Vec<u8>>,
    /// Explicit argv elements (`{args, [...]}` for `spawn_executable`), as bytes.
    pub args: Vec<Vec<u8>>,
    /// Explicit `argv[0]` (`{arg0, Name}` for `spawn_executable`), as bytes.
    pub arg0: Option<Vec<u8>>,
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

    /// Frames `chunk`. Records completed before a framing error are returned
    /// with it, so the reader delivers them before it closes the port.
    fn push_bytes(&mut self, chunk: &[u8]) -> (Vec<FramedInboundItem>, Result<(), CorePortErr>) {
        let mut out = Vec::new();
        let status = self.frame_chunk(chunk, &mut out);
        (out, status)
    }

    fn frame_chunk(
        &mut self,
        chunk: &[u8],
        out: &mut Vec<FramedInboundItem>,
    ) -> Result<(), CorePortErr> {
        match self.mode {
            CorePortFraming::Stream => {
                if !chunk.is_empty() {
                    out.push(FramedInboundItem::Data(chunk.to_vec()));
                }
            }
            CorePortFraming::Packet(width) => {
                let hdr_len = usize::from(width);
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
                        push_line_content_byte(&mut self.pending, cap, b'\r', out);
                    }
                    if b == b'\n' {
                        let bytes = core::mem::take(&mut self.pending);
                        out.push(FramedInboundItem::Line { eol: true, bytes });
                    } else if b == b'\r' {
                        self.cr_held = true;
                    } else {
                        push_line_content_byte(&mut self.pending, cap, b, out);
                    }
                }
            }
        }
        Ok(())
    }

    /// End of input: an incomplete `{packet, N}` frame is never delivered, so its
    /// storage is released now, before the reader waits for the child's exit.
    /// A partial line stays for [`Self::flush_eof`], which delivers it.
    fn drop_incomplete_packet(&mut self) {
        if matches!(self.mode, CorePortFraming::Packet(_)) {
            self.pending = Vec::new();
        }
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

struct AsyncFdWriteState {
    pending: Option<Vec<u8>>,
    writing: bool,
    pumping: bool,
    want_wake: bool,
    flushing: bool,
    closed: bool,
    io_failed: Option<u32>,
}

/// Nonblocking single-slot writer for inherited standard-stream descriptors
/// (`{fd, _, 1|2}`). Avoids setting `O_NONBLOCK` on the embedding host's shared
/// `stdout`/`stderr` open file description while delegating queueing and
/// watermark backpressure to [`PortTable`].
struct AsyncFdWriter {
    state: Mutex<AsyncFdWriteState>,
    cv: std::sync::Condvar,
    #[cfg(unix)]
    cancel_tx: Mutex<Option<std::os::fd::OwnedFd>>,
}

impl AsyncFdWriter {
    fn new(#[cfg(unix)] cancel_tx: Option<std::os::fd::OwnedFd>) -> Self {
        Self {
            state: Mutex::new(AsyncFdWriteState {
                pending: None,
                writing: false,
                pumping: false,
                want_wake: false,
                flushing: false,
                closed: false,
                io_failed: None,
            }),
            cv: std::sync::Condvar::new(),
            #[cfg(unix)]
            cancel_tx: Mutex::new(cancel_tx),
        }
    }

    fn try_enqueue(&self, data: &[u8]) -> SyncWriteOutcome {
        let mut st = lock_poisoned(&self.state);
        if st.closed {
            return SyncWriteOutcome::Closed(0);
        }
        if let Some(reason) = st.io_failed {
            return SyncWriteOutcome::Closed(reason);
        }
        if st.writing || st.pending.is_some() {
            st.want_wake = true;
            return SyncWriteOutcome::WouldBlock;
        }
        if data.is_empty() {
            return SyncWriteOutcome::Completed;
        }
        st.pending = Some(data.to_vec());
        self.cv.notify_one();
        SyncWriteOutcome::Completed
    }

    fn begin_flush(&self) -> bool {
        let mut st = lock_poisoned(&self.state);
        if st.closed || st.io_failed.is_some() {
            return false;
        }
        if st.writing || st.pending.is_some() || st.pumping || st.want_wake {
            st.flushing = true;
            st.want_wake = true;
            self.cv.notify_one();
            true
        } else {
            false
        }
    }

    fn close(&self) {
        {
            let mut st = lock_poisoned(&self.state);
            st.closed = true;
            st.pending = None;
            self.cv.notify_one();
        }
        #[cfg(unix)]
        if let Some(tx) = lock_poisoned(&self.cancel_tx).take() {
            let _ = rustix::io::write(&tx, &[1]);
            drop(tx);
        }
    }
}

#[cfg(unix)]
fn wait_writable_or_cancelled(
    file: &std::fs::File,
    cancel_rx: Option<&std::os::fd::OwnedFd>,
    writer: &AsyncFdWriter,
) -> std::io::Result<Option<rustix::event::PollFlags>> {
    use rustix::event::{PollFd, PollFlags, poll};
    loop {
        if lock_poisoned(&writer.state).closed {
            return Ok(None);
        }
        if let Some(cancel) = cancel_rx {
            let mut fds = [
                PollFd::new(file, PollFlags::OUT),
                PollFd::new(cancel, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Ok(_) => {
                    if !fds[1].revents().is_empty() || lock_poisoned(&writer.state).closed {
                        return Ok(None);
                    }
                    if !fds[0].revents().is_empty() {
                        return Ok(Some(fds[0].revents()));
                    }
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
        } else {
            let mut fds = [PollFd::new(file, PollFlags::OUT)];
            match poll(&mut fds, None) {
                Ok(_) if !fds[0].revents().is_empty() => return Ok(Some(fds[0].revents())),
                Ok(_) => continue,
                Err(rustix::io::Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }
}

#[cfg(not(unix))]
fn wait_writable_or_cancelled(_file: &std::fs::File, writer: &AsyncFdWriter) -> bool {
    if lock_poisoned(&writer.state).closed {
        return false;
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
    !lock_poisoned(&writer.state).closed
}

/// I/O strategy chosen once at `open_port({fd, ...})` admission
/// without mutating `O_NONBLOCK` on an inherited host open file description.
#[cfg(unix)]
#[derive(Debug)]
enum InheritedIoMode {
    /// Descriptor is already `O_NONBLOCK`, a private `/proc/self/fd/<N>`
    /// `O_NONBLOCK` reopen, a regular file, or a broken anonymous pipe whose
    /// writes fail immediately with `EPIPE`.
    DirectNonblocking,
    /// Socket descriptor using per-call `MSG_DONTWAIT` (and `MSG_NOSIGNAL` on
    /// writes) without setting `O_NONBLOCK` on the shared open file description.
    SocketDontWait,
    /// Blocking pipe shared by DREAM ports in this direction. The donor
    /// must leave I/O in this direction to DREAM so readiness holds.
    #[cfg(any(not(target_os = "linux"), test))]
    PollGatedBlocking(Arc<Mutex<()>>),
}

/// Writes `chunk` without mutating `O_NONBLOCK` on the caller's inherited
/// open file description. Polls `(fd POLLOUT, cancel_rx POLLIN)` before each
/// write attempt using the strategy chosen at admission. Returns `Ok(true)`
/// on full completion and `Ok(false)` when immediate close cancels the wait.
fn write_chunk_cancellable(
    file: &mut std::fs::File,
    chunk: &[u8],
    #[cfg(unix)] cancel_rx: Option<&std::os::fd::OwnedFd>,
    #[cfg(unix)] mode: &InheritedIoMode,
    writer: &AsyncFdWriter,
) -> std::io::Result<bool> {
    let mut offset = 0usize;
    while offset < chunk.len() {
        #[cfg(unix)]
        let result = {
            use rustix::event::PollFlags;
            let Some(revents) = wait_writable_or_cancelled(file, cancel_rx, writer)? else {
                return Ok(false);
            };
            if revents.contains(PollFlags::NVAL) {
                return Err(std::io::Error::from_raw_os_error(libc::EBADF));
            }
            match mode {
                InheritedIoMode::SocketDontWait => crate::net::raw_sockopt::send_ordinal(
                    file.as_raw_fd(),
                    &chunk[offset..],
                    libc::MSG_DONTWAIT,
                ),
                InheritedIoMode::DirectNonblocking => file.write(&chunk[offset..]),
                #[cfg(any(not(target_os = "linux"), test))]
                InheritedIoMode::PollGatedBlocking(lock) => {
                    let _guard = lock_poisoned(lock);
                    if lock_poisoned(&writer.state).closed {
                        return Ok(false);
                    }
                    let ready = match poll_pipe(file, PollFlags::OUT) {
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        result => result?,
                    };
                    if ready.contains(PollFlags::OUT) {
                        // 512 is the POSIX minimum PIPE_BUF. Poll again before
                        // the next write.
                        let remaining = &chunk[offset..];
                        file.write(&remaining[..remaining.len().min(512)])
                    } else if ready.intersects(PollFlags::ERR | PollFlags::HUP) {
                        Err(std::io::Error::from_raw_os_error(libc::EPIPE))
                    } else {
                        Err(ErrorKind::WouldBlock.into())
                    }
                }
            }
        };
        #[cfg(not(unix))]
        if lock_poisoned(&writer.state).closed {
            return Ok(false);
        }

        #[cfg(not(unix))]
        let result = file.write(&chunk[offset..]);
        match result {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => {
                offset = offset.saturating_add(n);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                #[cfg(not(unix))]
                if !wait_writable_or_cancelled(file, writer) {
                    return Ok(false);
                }
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

fn io_error_to_errno_atom(err: &std::io::Error, atoms: &AtomTable, fallback: u32) -> u32 {
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error()
        && let Some(name) = crate::errno::errno_name(code)
    {
        return atoms.intern(name);
    }
    let _ = (err, atoms);
    fallback
}

fn run_async_fd_writer(
    mut file: std::fs::File,
    #[cfg(unix)] cancel_rx: Option<std::os::fd::OwnedFd>,
    #[cfg(unix)] mode: InheritedIoMode,
    writer: Arc<AsyncFdWriter>,
    driver: Arc<OsSpawnPortDriver>,
) {
    loop {
        let chunk = {
            let mut st = lock_poisoned(&writer.state);
            while st.pending.is_none() && !st.closed {
                st = writer
                    .cv
                    .wait(st)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            let Some(chunk) = st.pending.take() else {
                return;
            };
            st.writing = true;
            chunk
        };
        match write_chunk_cancellable(
            &mut file,
            &chunk,
            #[cfg(unix)]
            cancel_rx.as_ref(),
            #[cfg(unix)]
            &mode,
            &writer,
        ) {
            Ok(false) => {
                lock_poisoned(&writer.state).writing = false;
                return;
            }
            Ok(true) => {
                let should_pump = {
                    let mut st = lock_poisoned(&writer.state);
                    st.writing = false;
                    let pump = !st.closed && (std::mem::take(&mut st.want_wake) || st.flushing);
                    if pump {
                        st.pumping = true;
                    }
                    pump
                };
                if should_pump {
                    if let Some(drain) = driver.drain.get()
                        && let (Some(table), Some(host)) =
                            (drain.table.upgrade(), drain.host.upgrade())
                    {
                        let _ = table.on_io_writable(drain.port, host.as_ref());
                    }
                    let finish_now = {
                        let mut st = lock_poisoned(&writer.state);
                        st.pumping = false;
                        st.flushing && !st.closed && st.pending.is_none()
                    };
                    if finish_now {
                        if let Some(drain) = driver.drain.get()
                            && let (Some(table), Some(host)) =
                                (drain.table.upgrade(), drain.host.upgrade())
                        {
                            table.finish_close(drain.port, host.as_ref());
                            if let Some(stores) = drain.stores.upgrade() {
                                stores.retire(&table, drain.port);
                            }
                        }
                        return;
                    }
                }
            }
            Err(err) => {
                let reason_atom = driver.drain.get().map_or(0, |drain| {
                    io_error_to_errno_atom(&err, &drain.atom_table, drain.closed_atom)
                });
                let (was_closed, was_flushing) = {
                    let mut st = lock_poisoned(&writer.state);
                    st.writing = false;
                    st.io_failed = Some(reason_atom);
                    (st.closed, st.flushing)
                };
                if !was_closed
                    && let Some(drain) = driver.drain.get()
                    && let (Some(table), Some(host)) = (drain.table.upgrade(), drain.host.upgrade())
                {
                    if was_flushing {
                        table.finish_close(drain.port, host.as_ref());
                    } else {
                        let reason = DetachedTerm::immediate(RawWord::atom(reason_atom));
                        let _ = table.close_port_now(drain.port, &reason, host.as_ref());
                    }
                    if let Some(stores) = drain.stores.upgrade() {
                        stores.retire(&table, drain.port);
                    }
                }
                return;
            }
        }
    }
}

/// Synchronous nonblocking OS child-process [`PortDriver`] (`#![forbid(unsafe_code)]`).
pub struct OsSpawnPortDriver {
    driver_name: &'static str,
    os_pid: AtomicU32,
    closed: AtomicBool,
    /// Set as soon as input reading is cancelled (either when flushing close begins
    /// on a duplex fd port or on immediate close) so the reader loop exits cleanly
    /// without racing with `PortTable` metadata retention.
    reader_cancelled: AtomicBool,
    writable: bool,
    ebadf_atom: u32,
    /// Shared with a running [`WriteDrain`] thread while it waits for the pipe.
    stdin: Mutex<Option<Arc<std::fs::File>>>,
    /// Nonblocking async writer for inherited standard-stream output (`{fd, _, 1|2}`).
    async_writer: Option<Arc<AsyncFdWriter>>,
    /// Write end of the reader-loop cancellation pipe; written and dropped on close
    /// so blocked `poll(2)` readers exit immediately.
    #[cfg(unix)]
    cancel_tx: Mutex<Option<std::os::fd::OwnedFd>>,
    /// Set once the port is reserved: what the drain or async writer thread notifies.
    drain: std::sync::OnceLock<WriteDrain>,
    /// A drain thread is running.
    draining: AtomicBool,
    /// A write would have blocked since the drain thread last retried.
    drain_wanted: AtomicBool,
    /// Test-only hook simulating background drain thread spawn failure.
    #[cfg(test)]
    fail_drain_spawn: AtomicBool,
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
    stores: Weak<PortStores>,
    atom_table: Arc<AtomTable>,
    closed_atom: u32,
}

impl OsSpawnPortDriver {
    fn new(
        driver_name: &'static str,
        writable: bool,
        ebadf_atom: u32,
        async_writer: Option<Arc<AsyncFdWriter>>,
        #[cfg(unix)] cancel_tx: Option<std::os::fd::OwnedFd>,
    ) -> Self {
        Self {
            driver_name,
            os_pid: AtomicU32::new(0),
            closed: AtomicBool::new(false),
            reader_cancelled: AtomicBool::new(false),
            writable,
            ebadf_atom,
            stdin: Mutex::new(None),
            async_writer,
            #[cfg(unix)]
            cancel_tx: Mutex::new(cancel_tx),
            drain: std::sync::OnceLock::new(),
            draining: AtomicBool::new(false),
            drain_wanted: AtomicBool::new(false),
            #[cfg(test)]
            fail_drain_spawn: AtomicBool::new(false),
        }
    }

    fn attach_spawned(&self, os_pid: u32, stdin: Option<std::fs::File>) {
        self.os_pid.store(os_pid, Ordering::Release);
        *lock_poisoned(&self.stdin) = stdin.map(Arc::new);
    }

    fn io_error_atom(&self, err: &std::io::Error) -> u32 {
        self.drain.get().map_or(0, |drain| {
            io_error_to_errno_atom(err, &drain.atom_table, drain.closed_atom)
        })
    }

    /// Asks for queued output to be retried once stdin is writable, starting
    /// the drain thread if none is running.
    fn request_drain(self: &Arc<Self>) -> std::io::Result<()> {
        if self.async_writer.is_some() {
            return Ok(());
        }
        self.drain_wanted.store(true, Ordering::Release);
        if self.drain.get().is_none() || self.draining.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        #[cfg(test)]
        if self.fail_drain_spawn.load(Ordering::Acquire) {
            self.draining.store(false, Ordering::Release);
            return Err(std::io::Error::from_raw_os_error(libc::EAGAIN));
        }
        let driver = Arc::clone(self);
        if let Err(err) = std::thread::Builder::new()
            .name("dreamvm-port-drain".to_owned())
            .spawn(move || driver.run_drain())
        {
            self.draining.store(false, Ordering::Release);
            return Err(err);
        }
        Ok(())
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

    fn signal_reader_cancel(&self) {
        self.reader_cancelled.store(true, Ordering::Release);
        #[cfg(unix)]
        if let Some(tx) = lock_poisoned(&self.cancel_tx).take() {
            let _ = rustix::io::write(&tx, &[1]);
            drop(tx);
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
        if let Some(ref writer) = self.async_writer {
            return writer.try_enqueue(data);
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

    fn flush(&self) -> bool {
        let flushing = self
            .async_writer
            .as_ref()
            .is_some_and(|writer| writer.begin_flush());
        if flushing {
            // Cancel any duplex input reader immediately when close begins rather
            // than waiting for output drain to finish; `PortRuntimeMeta` stays
            // live until `finish_close` retires the flushing port.
            self.signal_reader_cancel();
        }
        flushing
    }

    fn close(&self) {
        let first_close = !self.closed.swap(true, Ordering::AcqRel);
        {
            let mut guard = match self.stdin.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *guard = None;
        }
        if let Some(ref writer) = self.async_writer {
            writer.close();
        }
        self.signal_reader_cancel();
        if first_close
            && let Some(drain) = self.drain.get()
            && let (Some(table), Some(stores)) = (drain.table.upgrade(), drain.stores.upgrade())
        {
            stores.retire(&table, drain.port);
        }
    }
}

// ============================================================================
// `CorePortHost` Bridging `PortTable` + `DirectoryIoTrapHost` + OS Children
// ============================================================================

#[derive(Clone, Debug)]
struct PortRuntimeMeta {
    name_label: Vec<u8>,
    os_pid: Option<u32>,
    framing: CorePortFraming,
    binary_mode: bool,
    exit_status: bool,
    eof: bool,
    parallelism: bool,
    /// `false` while the port slot is reserved but not yet published in `PortTable`,
    /// so concurrent `on_linked_process_exit` sweeps never evict unpublished metadata.
    published: bool,
}

const PACKET_CHUNK_BITS: u32 = 10;
const PACKET_CHUNK_LEN: usize = 1 << PACKET_CHUNK_BITS;
const PACKET_CHUNKS: usize = 256;
const PACKET_EMPTY: u64 = u64::MAX;

/// Lock-free generational `(generation, packet_width)` table indexed by `PortTable` slot.
/// Lets [`CorePortHost::port_command`] resolve `{packet, 1|2|4}` framing with zero mutexes.
struct SlotPacketTable {
    chunks: Box<[OnceLock<Box<[AtomicU64]>>]>,
}

impl SlotPacketTable {
    fn new() -> Self {
        let mut chunks = Vec::with_capacity(PACKET_CHUNKS);
        for _ in 0..PACKET_CHUNKS {
            chunks.push(OnceLock::new());
        }
        Self {
            chunks: chunks.into_boxed_slice(),
        }
    }

    fn set(&self, port: RawWord, width: u8) {
        let Some((local_id, generation)) = port.as_port() else {
            return;
        };
        let chunk_idx = (local_id as usize) >> PACKET_CHUNK_BITS;
        let Some(cell) = self.chunks.get(chunk_idx) else {
            return;
        };
        let slot_idx = (local_id as usize) & (PACKET_CHUNK_LEN - 1);
        let chunk = cell.get_or_init(|| {
            (0..PACKET_CHUNK_LEN)
                .map(|_| AtomicU64::new(PACKET_EMPTY))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let packed = (u64::from(generation) << 8) | u64::from(width);
        chunk[slot_idx].store(packed, Ordering::Release);
    }

    /// Returns `Some(width)` when `port`'s slot index falls inside the lock-free slab.
    /// Returns `None` only if `local_id` exceeds the lock-free slab capacity (`>= 262_144`).
    fn get_in_slab(&self, port: RawWord) -> Option<u8> {
        let Some((local_id, generation)) = port.as_port() else {
            return Some(0);
        };
        let chunk_idx = (local_id as usize) >> PACKET_CHUNK_BITS;
        let cell = self.chunks.get(chunk_idx)?;
        let Some(chunk) = cell.get() else {
            return Some(0);
        };
        let slot_idx = (local_id as usize) & (PACKET_CHUNK_LEN - 1);
        let packed = chunk[slot_idx].load(Ordering::Acquire);
        if packed != PACKET_EMPTY && (packed >> 8) == u64::from(generation) {
            Some((packed & 0xff) as u8)
        } else {
            Some(0)
        }
    }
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
    /// Per-port metadata, data cells and RAM-file index, retired together.
    stores: Arc<PortStores>,
    /// Lock-free per-slot `{packet, N}` width mirrored from `metas` for `port_command`.
    slot_packets: SlotPacketTable,
    /// Count of live `ram_file_drv` drivers; skips `ram_files` lock in `port_command` when `0`.
    ram_file_count: Arc<AtomicUsize>,
    /// The VM's environment table, which every spawned child starts from.
    environment: Arc<EnvStore>,
    /// The `tcp_inet` / `udp_inet` drivers' shared state.
    inet: Arc<InetHost>,
    /// For drivers that name a POSIX error when they end their port.
    atom_table: Arc<AtomTable>,
    /// Capability policy governing `open_port/2`.
    policy: std::sync::RwLock<CorePortPolicy>,
    /// Weak handles to live OS spawn / inherited-fd port drivers so dropping
    /// `CorePortHost` wakes idle/blocked async fd writers and cancels readers.
    os_drivers: Mutex<Vec<Weak<OsSpawnPortDriver>>>,
}

impl Drop for CorePortHost {
    fn drop(&mut self) {
        self.stop();
    }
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
        Self::with_fd_custody(
            dir,
            atoms,
            code,
            max_ports,
            max_buffer_bytes,
            Arc::default(),
        )
    }

    /// [`Self::new`] with the descriptor select state the VM's `socket` NIF
    /// also uses, so a descriptor that both select reports to the latest of
    /// them.
    pub fn with_fd_custody(
        dir: Arc<PidSlotDirectory>,
        atoms: &Arc<AtomTable>,
        code: CodeServerSource,
        max_ports: usize,
        max_buffer_bytes: usize,
        custody: Arc<FdCustodyTable>,
    ) -> Self {
        let port_atoms = CorePortAtoms::new(atoms);
        let table = Arc::new(PortTable::new(
            max_ports,
            max_buffer_bytes,
            port_atoms.noproc,
            port_atoms.closed,
        ));
        let trap_host = Arc::new(DirectoryIoTrapHost::new(dir, port_atoms.as_port_atom_ids()));
        let inet = Arc::new(InetHost::with_fd_custody(
            Arc::clone(&table),
            Arc::clone(&trap_host),
            Arc::clone(atoms),
            code,
            custody,
        ));
        let stores = Arc::new(PortStores::default());
        let stores_on_close = Arc::downgrade(&stores);
        inet.set_on_close(move |port| {
            if let Some(stores) = stores_on_close.upgrade() {
                stores.forget(port);
            }
        });
        Self {
            table,
            trap_host,
            atoms: port_atoms,
            max_buffer_bytes: max_buffer_bytes.max(1),
            stores,
            slot_packets: SlotPacketTable::new(),
            ram_file_count: Arc::new(AtomicUsize::new(0)),
            environment: Arc::new(EnvStore::from_host()),
            inet,
            atom_table: Arc::clone(atoms),
            policy: std::sync::RwLock::new(CorePortPolicy::AllowAll),
            os_drivers: Mutex::new(Vec::new()),
        }
    }

    /// Closes the spawned-program, descriptor and inet ports and ends the inet
    /// readiness thread. Dropping the host does the same. Call it without any
    /// port's lock held.
    pub fn stop(&self) {
        let drivers = std::mem::take(&mut *lock_poisoned(&self.os_drivers));
        for drv in drivers.iter().filter_map(Weak::upgrade) {
            drv.close();
        }
        self.inet.stop();
    }

    fn register_os_driver(&self, drv: &Arc<OsSpawnPortDriver>) {
        let mut drivers = lock_poisoned(&self.os_drivers);
        drivers.retain(|w| w.strong_count() > 0);
        drivers.push(Arc::downgrade(drv));
    }

    /// Configures the [`CorePortPolicy`] enforced by [`Self::open_port`].
    pub fn set_port_policy(&self, policy: CorePortPolicy) {
        *self
            .policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
    }

    /// Configures the maximum number of simultaneously open ports (`+Q`, `DREAMVM_MAX_PORTS`, `ERL_MAX_PORTS`, `[limits] max_ports`).
    pub fn set_max_ports(&self, max_ports: usize) {
        self.table.set_max_ports(max_ports);
    }

    /// Returns the configured maximum number of simultaneously open ports.
    #[must_use]
    pub fn max_ports(&self) -> usize {
        self.table.max_ports()
    }

    /// Number of ports that can still hold external I/O (used by `SNAP-1` pre-I/O
    /// readiness check).
    ///
    /// Counts the port table's live and flushing ports rather than the host's
    /// metadata, which a port opened without it (an `accept`ed `tcp_inet`
    /// connection) never has. A flushing port's driver is still draining output.
    #[must_use]
    pub fn active_external_port_count(&self) -> usize {
        self.table
            .live_ports()
            .into_iter()
            .filter(|&port| self.table.port_info(port).is_some())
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
                let name: String = command.iter().take(255).map(|&b| char::from(b)).collect();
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
        if let CorePortFraming::Packet(width) = opts.framing
            && !matches!(width, 1 | 2 | 4)
        {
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
                        cb("ram_file", &String::from_utf8_lossy(cmd));
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::RamFile(_) | CorePortOpenName::Inet(_, _) => {}
                CorePortOpenName::Spawn(cmd_bytes) => {
                    if let Some(factory) = virtual_ports
                        && let Ok(cmd_str) = core::str::from_utf8(cmd_bytes)
                        && let Some(driver) = factory(cmd_str)
                    {
                        let port = self.table.open_port(
                            sched_home,
                            owner_pid,
                            PortDriverKind::Custom(driver),
                            table_cfg,
                            self.trap_host.as_ref(),
                        )?;
                        self.record_meta(port, cmd_bytes.clone(), None, &opts);
                        return Ok(port);
                    }
                    if let Some(cb) = audit {
                        cb("spawn", &String::from_utf8_lossy(cmd_bytes));
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::SpawnExecutable(path) => {
                    if let Some(cb) = audit {
                        cb("spawn_executable", &String::from_utf8_lossy(path));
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
                        cb("trace_ip", &String::from_utf8_lossy(cmd));
                    }
                    return Err(CorePortErr::Io(std::io::Error::from(
                        ErrorKind::PermissionDenied,
                    )));
                }
                CorePortOpenName::TraceFile(cmd) => {
                    if let Some(cb) = audit {
                        cb("trace_file", &String::from_utf8_lossy(cmd));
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
                let driver =
                    RamFileDriver::new(Arc::clone(&state), Arc::clone(&self.ram_file_count));
                let port = self.table.open_port(
                    sched_home,
                    owner_pid,
                    PortDriverKind::Custom(Box::new(driver)),
                    table_cfg,
                    self.trap_host.as_ref(),
                )?;
                self.record_meta(port, command, None, &opts);
                lock_poisoned(&self.stores.ram_files).insert(port.0, Arc::downgrade(&state));
                // A port that closed before the entry existed retired nothing: look
                // again with the entry in place.
                self.stores.retire(&self.table, port);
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
                // The command's arguments are ASCII numbers, so other bytes cannot parse.
                let driver = core::str::from_utf8(&command)
                    .ok()
                    .and_then(|text| TraceIpDriver::start(text).ok())
                    .ok_or_else(|| {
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
            CorePortOpenName::Spawn(cmd_bytes) => {
                // As ERTS `spawn_start`: the shell `exec`s the command line,
                // so the port program replaces the shell.
                let mut cmd = Command::new("/bin/sh");
                cmd.arg("-c")
                    .arg(os_string([b"exec ".as_slice(), &cmd_bytes].concat())?);
                self.spawn_command_port(
                    "spawn", cmd_bytes, cmd, sched_home, owner_pid, table_cfg, &opts,
                )
            }
            CorePortOpenName::Fd { input, output } => {
                self.open_fd_port(input, output, sched_home, owner_pid, table_cfg, &opts)
            }
            CorePortOpenName::SpawnExecutable(path) => {
                if path.is_empty() {
                    return Err(CorePortErr::BadArg);
                }
                let mut cmd = Command::new(os_string(path.clone())?);
                for arg in &opts.args {
                    cmd.arg(os_string(arg.clone())?);
                }
                #[cfg(unix)]
                if let Some(ref arg0) = opts.arg0 {
                    use std::os::unix::process::CommandExt;
                    cmd.arg0(os_string(arg0.clone())?);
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
        name_label: Vec<u8>,
        os_pid: Option<u32>,
        opts: &CorePortOpenOpts,
    ) {
        self.record_meta_with_state(port, name_label, os_pid, opts, true);
    }

    fn record_reserved_meta(
        &self,
        port: RawWord,
        name_label: Vec<u8>,
        os_pid: Option<u32>,
        opts: &CorePortOpenOpts,
    ) {
        self.record_meta_with_state(port, name_label, os_pid, opts, false);
    }

    fn record_meta_with_state(
        &self,
        port: RawWord,
        name_label: Vec<u8>,
        os_pid: Option<u32>,
        opts: &CorePortOpenOpts,
        published: bool,
    ) {
        let packet_width = match opts.framing {
            CorePortFraming::Packet(width) => width,
            _ => 0,
        };
        self.slot_packets.set(port, packet_width);
        let mut g = lock_poisoned(&self.stores.metas);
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
                published,
            },
        );
    }

    fn mark_meta_published(&self, port: RawWord) {
        let mut g = lock_poisoned(&self.stores.metas);
        if self.table.port_info(port).is_some() {
            if let Some(meta) = g.get_mut(&port.0) {
                meta.published = true;
            }
        } else {
            g.remove(&port.0);
        }
    }

    fn retire_meta(&self, port: RawWord) {
        self.stores.retire(&self.table, port);
    }

    /// Drops the published metadata, data cell and RAM-file index entry of every port that
    /// is no longer live.
    fn prune_closed_metas(&self) {
        let live = |raw: &u64| self.table.port_info(RawWord(*raw)).is_some();
        lock_poisoned(&self.stores.metas).retain(|raw, meta| !meta.published || live(raw));
        lock_poisoned(&self.stores.data).retain(|raw, _| live(raw));
        lock_poisoned(&self.stores.ram_files).retain(|raw, _| live(raw));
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
        let name_label = CorePortOpenName::Fd { input, output }.command();
        self.open_fd_port_with_files(
            name_label, reader, writer, sched_home, owner_pid, table_cfg, opts,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_fd_port_with_files(
        &self,
        name_label: Vec<u8>,
        reader: Option<std::fs::File>,
        writer: Option<std::fs::File>,
        sched_home: u16,
        owner_pid: RawWord,
        table_cfg: CoreActorPortConfig,
        opts: &CorePortOpenOpts,
    ) -> Result<RawWord, CorePortErr> {
        #[cfg(unix)]
        let (reader, reader_mode) = match reader {
            Some(file) => {
                let (admitted, mode) = admit_inherited_fd(file, false).map_err(CorePortErr::Io)?;
                (Some(admitted), mode)
            }
            None => (None, InheritedIoMode::DirectNonblocking),
        };
        #[cfg(unix)]
        let (writer, writer_mode) = match writer {
            Some(file) => {
                let (admitted, mode) = admit_inherited_fd(file, true).map_err(CorePortErr::Io)?;
                (Some(admitted), mode)
            }
            None => (None, InheritedIoMode::DirectNonblocking),
        };
        let reservation = self.table.reserve_port(sched_home, owner_pid)?;
        let port = reservation.port();
        #[cfg(unix)]
        let (cancel_rx, cancel_tx) = if reader.is_some() {
            let (rx, tx) = make_cancel_pipe().map_err(CorePortErr::Io)?;
            (Some(rx), Some(tx))
        } else {
            (None, None)
        };
        #[cfg(unix)]
        let (write_cancel_rx, write_cancel_tx) = if writer.is_some() {
            let (rx, tx) = make_cancel_pipe().map_err(CorePortErr::Io)?;
            (Some(rx), Some(tx))
        } else {
            (None, None)
        };
        let async_writer = writer.as_ref().map(|_| {
            Arc::new(AsyncFdWriter::new(
                #[cfg(unix)]
                write_cancel_tx,
            ))
        });
        let drv = Arc::new(OsSpawnPortDriver::new(
            "fd",
            opts.write,
            self.atoms.ebadf,
            async_writer.clone(),
            #[cfg(unix)]
            cancel_tx,
        ));
        let drv_handle = Arc::clone(&drv);
        let _ = drv_handle.drain.set(WriteDrain {
            port,
            table: Arc::downgrade(&self.table),
            host: Arc::downgrade(&self.trap_host),
            stores: Arc::downgrade(&self.stores),
            atom_table: Arc::clone(&self.atom_table),
            closed_atom: self.atoms.closed,
        });
        // There is no child, so no exit status; the port's name is `"In/Out"`.
        let opts = CorePortOpenOpts {
            exit_status: false,
            ..opts.clone()
        };

        if let (Some(writer_file), Some(aw)) = (writer, async_writer) {
            let drv_for_writer = Arc::clone(&drv_handle);
            if let Err(err) = std::thread::Builder::new()
                .name("dreamvm-fd-writer".to_owned())
                .spawn(move || {
                    run_async_fd_writer(
                        writer_file,
                        #[cfg(unix)]
                        write_cancel_rx,
                        #[cfg(unix)]
                        writer_mode,
                        aw,
                        drv_for_writer,
                    );
                })
            {
                drv_handle.close();
                return Err(CorePortErr::Io(err));
            }
        }

        let start_tx = if let Some(reader) = reader {
            let table = Arc::clone(&self.table);
            let trap_host = Arc::clone(&self.trap_host);
            let stores = Arc::clone(&self.stores);
            let atoms = self.atoms;
            let max_pkt_bytes = self.max_buffer_bytes;
            let meta = PortRuntimeMeta {
                name_label: name_label.clone(),
                os_pid: None,
                framing: opts.framing,
                binary_mode: opts.binary_mode,
                exit_status: false,
                eof: opts.eof,
                parallelism: opts.parallelism,
                published: true,
            };
            let (start_tx, start_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let drv_for_reader = Arc::clone(&drv_handle);
            if let Err(err) = std::thread::Builder::new()
                .name("dreamvm-port-reader".to_owned())
                .spawn(move || {
                    if start_rx.recv().is_err() {
                        return;
                    }
                    run_os_port_reader_loop(
                        port,
                        Some(reader),
                        None,
                        #[cfg(unix)]
                        cancel_rx,
                        #[cfg(unix)]
                        reader_mode,
                        drv_for_reader,
                        table,
                        trap_host,
                        stores,
                        atoms,
                        meta,
                        max_pkt_bytes,
                    );
                })
            {
                drv_handle.close();
                return Err(CorePortErr::Io(err));
            }
            Some(start_tx)
        } else {
            None
        };

        self.record_reserved_meta(port, name_label, None, &opts);
        match reservation.publish(
            PortDriverKind::Custom(Box::new(OsSpawnDriverRef(drv))),
            table_cfg,
            self.trap_host.as_ref(),
        ) {
            Ok(port) => {
                self.mark_meta_published(port);
                self.register_os_driver(&drv_handle);
                if let Some(tx) = start_tx {
                    let _ = tx.send(());
                }
                Ok(port)
            }
            Err(err) => {
                lock_poisoned(&self.stores.metas).remove(&port.0);
                drv_handle.close();
                drop(start_tx);
                Err(err.into())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_command_port(
        &self,
        driver_name: &'static str,
        name_label: Vec<u8>,
        mut cmd: Command,
        sched_home: u16,
        owner_pid: RawWord,
        table_cfg: CoreActorPortConfig,
        opts: &CorePortOpenOpts,
    ) -> Result<RawWord, CorePortErr> {
        if let Some(ref cd) = opts.cd {
            cmd.current_dir(os_string(cd.clone())?);
        }
        // As ERTS: a child starts from the VM's environment table, then the
        // port's `{env, ...}` option sets or (with `false`) removes entries.
        cmd.env_clear().envs(self.environment.snapshot());
        for (k, v) in &opts.env {
            if k.is_empty() || k.contains(&0) || k.contains(&b'=') {
                return Err(CorePortErr::BadArg);
            }
            let key = os_string(k.clone())?;
            match v {
                Some(val) => {
                    if val.contains(&0) {
                        return Err(CorePortErr::BadArg);
                    }
                    cmd.env(key, os_string(val.clone())?);
                }
                None => {
                    cmd.env_remove(key);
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
                            pipe_cloexec().map_err(std::io::Error::from)?;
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
                    let (child_in, parent_in) = pipe_cloexec().map_err(std::io::Error::from)?;
                    mappings.push(FdMapping {
                        parent_fd: child_in,
                        child_fd: 3,
                    });
                    custom_stdin = Some(std::fs::File::from(parent_in));
                }
                if opts.read {
                    let (parent_out, child_out) = pipe_cloexec().map_err(std::io::Error::from)?;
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

        // As ERTS: every port program leads its own session.
        #[cfg(unix)]
        crate::new_session::start_in_new_session(&mut cmd);

        // Reserve unpublished port-table capacity before spawning the OS child
        // process so `+Q` / `system_limit` rejections never start an orphaned
        // subprocess and concurrent callers never observe an uninitialized slot.
        let reservation = self.table.reserve_port(sched_home, owner_pid)?;
        let port = reservation.port();
        #[cfg(unix)]
        let (cancel_rx, cancel_tx) = if opts.read {
            let (rx, tx) = make_cancel_pipe().map_err(CorePortErr::Io)?;
            (Some(rx), Some(tx))
        } else {
            (None, None)
        };
        let drv = Arc::new(OsSpawnPortDriver::new(
            driver_name,
            opts.write,
            self.atoms.ebadf,
            None,
            #[cfg(unix)]
            cancel_tx,
        ));
        let drv_handle = Arc::clone(&drv);

        let mut child = spawn_command_cloexec(&mut cmd).map_err(CorePortErr::Io)?;
        let os_pid = child.id();

        let stdin_file = if let Some(f) = custom_stdin {
            if let Err(err) = set_nonblocking_fd(&f) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CorePortErr::Io(err));
            }
            Some(f)
        } else if let Some(child_stdin) = child.stdin.take() {
            let f = std::fs::File::from(std::os::fd::OwnedFd::from(child_stdin));
            if let Err(err) = set_nonblocking_fd(&f) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CorePortErr::Io(err));
            }
            Some(f)
        } else {
            None
        };

        let stdout_file: Option<std::fs::File> = if let Some(f) = custom_stdout {
            if let Err(err) = set_nonblocking_fd(&f) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CorePortErr::Io(err));
            }
            Some(f)
        } else if let Some(child_stdout) = child.stdout.take() {
            let f = std::fs::File::from(std::os::fd::OwnedFd::from(child_stdout));
            if let Err(err) = set_nonblocking_fd(&f) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CorePortErr::Io(err));
            }
            Some(f)
        } else {
            None
        };

        drv_handle.attach_spawned(os_pid, stdin_file);
        let _ = drv_handle.drain.set(WriteDrain {
            port,
            table: Arc::downgrade(&self.table),
            host: Arc::downgrade(&self.trap_host),
            stores: Arc::downgrade(&self.stores),
            atom_table: Arc::clone(&self.atom_table),
            closed_atom: self.atoms.closed,
        });

        let table = Arc::clone(&self.table);
        let trap_host = Arc::clone(&self.trap_host);
        let stores = Arc::clone(&self.stores);
        let atoms = self.atoms;
        let max_pkt_bytes = self.max_buffer_bytes;
        let meta = PortRuntimeMeta {
            name_label: name_label.clone(),
            os_pid: Some(os_pid),
            framing: opts.framing,
            binary_mode: opts.binary_mode,
            exit_status: opts.exit_status,
            eof: opts.eof,
            parallelism: opts.parallelism,
            published: true,
        };

        // Hand sole `Child` custody to the OS port worker thread once the port
        // publishes so `Child::wait()` never runs on a BEAM scheduler thread.
        let (start_tx, start_rx) = std::sync::mpsc::sync_channel::<Child>(1);
        let drv_for_reader = Arc::clone(&drv_handle);
        if let Err(err) = std::thread::Builder::new()
            .name("dreamvm-port-reader".to_owned())
            .spawn(move || {
                let Ok(child) = start_rx.recv() else {
                    return;
                };
                run_os_port_reader_loop(
                    port,
                    stdout_file,
                    Some(child),
                    #[cfg(unix)]
                    cancel_rx,
                    #[cfg(unix)]
                    InheritedIoMode::DirectNonblocking,
                    drv_for_reader,
                    table,
                    trap_host,
                    stores,
                    atoms,
                    meta,
                    max_pkt_bytes,
                );
            })
        {
            let _ = child.kill();
            let _ = child.wait();
            drv_handle.close();
            return Err(CorePortErr::Io(err));
        }

        self.record_reserved_meta(port, name_label, Some(os_pid), opts);
        match reservation.publish(
            PortDriverKind::Custom(Box::new(OsSpawnDriverRef(drv))),
            table_cfg,
            self.trap_host.as_ref(),
        ) {
            Ok(port) => {
                self.mark_meta_published(port);
                self.register_os_driver(&drv_handle);
                let _ = start_tx.send(child);
                Ok(port)
            }
            Err(err) => {
                lock_poisoned(&self.stores.metas).remove(&port.0);
                let _ = child.kill();
                let _ = child.wait();
                drv_handle.close();
                drop(start_tx);
                Err(err.into())
            }
        }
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
        let packet = self.slot_packets.get_in_slab(port).unwrap_or_else(|| {
            match lock_poisoned(&self.stores.metas)
                .get(&port.0)
                .map(|m| m.framing)
            {
                Some(CorePortFraming::Packet(width)) => width,
                _ => 0,
            }
        });
        let result = self.inet.around_command(|| {
            self.in_call(traces, |host| {
                self.table
                    .port_command(port, caller_pid, data, packet, flags, host)
            })
        })?;
        self.deliver_ram_file_replies(port);
        Ok(result)
    }

    /// Delivers the replies a `ram_file_drv` command queued as `{Port, {data, Reply}}`.
    fn deliver_ram_file_replies(&self, port: RawWord) {
        if self.ram_file_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let state = {
            let mut files = lock_poisoned(&self.stores.ram_files);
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
        self.retire_meta(port);
        Ok(())
    }

    /// Closes a port (`erlang:port_close/1`), delivering `'EXIT'` / `'DOWN'` signals.
    ///
    /// # Errors
    /// Returns [`CorePortErr`] if `port` does not exist or is already closing.
    pub fn close_port(&self, port: RawWord, reason_atom: u32) -> Result<(), CorePortErr> {
        self.table
            .close_port(port, reason_atom, self.trap_host.as_ref())?;
        self.retire_meta(port);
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
        self.retire_meta(port);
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
        self.retire_meta(port);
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

    /// [`Self::port_control`] for a process that can park until the driver
    /// completes the call.
    ///
    /// # Errors
    /// As [`Self::port_control`].
    pub fn port_control_start(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        command: u32,
        data: &[u8],
        traces: &mut dyn PortTraceSink,
    ) -> Result<PortControlStart, CorePortErr> {
        Ok(self.in_call(traces, |host| {
            self.table
                .port_control_start(port, caller_pid, command, data, host)
        })?)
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
        self.stores
            .metas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&port.0)
            .is_some_and(|m| m.parallelism)
    }

    /// Returns `(name_label, os_pid)` metadata for a live port (`port_info(Port, name | os_pid)`).
    /// The name is the command's bytes, which `port_info` lists one character each.
    pub fn port_name_and_os_pid(&self, port: RawWord) -> Option<(Vec<u8>, Option<u32>)> {
        // A closing port still answers `port_info` while it flushes.
        self.table.port_info(port)?;
        if let Some(m) = lock_poisoned(&self.stores.metas).get(&port.0) {
            return Some((m.name_label.clone(), m.os_pid));
        }
        let drv_name = self.table.port_driver_name(port).unwrap_or("port");
        Some((drv_name.as_bytes().to_vec(), None))
    }

    /// Returns `erlang:port_info/1` snapshot for `port`.
    pub fn port_info(&self, port: RawWord) -> Option<PortInfo> {
        self.table.port_info(port)
    }

    /// Stores `data` as `port`'s data cell (`erlang:port_set_data/2`).
    ///
    /// Returns `false`, leaving the cell alone, when `port` is not a live port. A
    /// port that is flushing its close is not live, as in OTP (`ERTS_PORT_SFLGS_INVALID_LOOKUP`).
    pub fn set_port_data(&self, port: RawWord, data: DetachedTerm) -> bool {
        let mut cells = self.stores.data.lock().unwrap_or_else(|e| e.into_inner());
        if !self.table.lookup_probe(port).is_alive() {
            return false;
        }
        // Keep the table from outliving its ports: drop the cells of closed ports
        // once the table is larger than the set of live ports could explain.
        if cells.len() >= 64 && cells.len() >= 2 * self.table.live_port_count().max(1) {
            cells.retain(|&word, _| self.table.port_info(RawWord(word)).is_some());
        }
        cells.insert(port.0, Arc::new(data));
        // A port that closed after the check above retired its cell before this one
        // existed, so nothing else would remove it: look again with the cell in place.
        if !self.table.lookup_probe(port).is_alive() {
            cells.remove(&port.0);
            return false;
        }
        true
    }

    /// Runs `read` on `port`'s data cell (`erlang:port_get_data/1`): `Some` with
    /// the stored term, or `None` when none was stored. Returns `None` without
    /// calling `read` when `port` is not a live port (a flushing port is not live).
    /// `read` runs without the cell table's lock, so it may use the host.
    pub fn with_port_data<R>(
        &self,
        port: RawWord,
        read: impl FnOnce(Option<&DetachedTerm>) -> R,
    ) -> Option<R> {
        if !self.table.lookup_probe(port).is_alive() {
            return None;
        }
        let cell = lock_poisoned(&self.stores.data).get(&port.0).cloned();
        // A missing cell may be one the port's retirement just removed: a port that
        // closed first has no data to read, as in OTP, rather than `undefined`.
        if cell.is_none() && !self.table.lookup_probe(port).is_alive() {
            return None;
        }
        Some(read(cell.as_deref()))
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
        if closed_count > 0 {
            self.prune_closed_metas();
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
        if closed_count > 0 {
            self.prune_closed_metas();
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
        ) && let Err(err) = self.0.request_drain()
        {
            return SyncWriteOutcome::Closed(self.0.io_error_atom(&err));
        }
        outcome
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.control(command, data)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.call(command, data)
    }

    fn flush(&self) -> bool {
        self.0.flush()
    }

    fn close(&self) {
        self.0.close();
    }
}

#[cfg(unix)]
fn pipe_cloexec() -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    pipe_with_cloexec(false)
}

#[cfg(unix)]
fn make_cancel_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    pipe_with_cloexec(true).map_err(std::io::Error::from)
}

// On hosts without pipe2, exclude cooperating child spawns until both ends
// of a new pipe are close-on-exec.
#[cfg(all(
    unix,
    any(
        target_vendor = "apple",
        target_os = "aix",
        target_os = "espidf",
        target_os = "haiku",
        target_os = "horizon",
        target_os = "nto"
    )
))]
static PIPE_SPAWN_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Spawn a child while excluding pipe creation that sets close-on-exec in
/// a separate syscall. The lock is released before returning the child.
///
/// # Errors
///
/// Returns any error from [`Command::spawn`].
pub fn spawn_command_cloexec(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(all(
        unix,
        any(
            target_vendor = "apple",
            target_os = "aix",
            target_os = "espidf",
            target_os = "haiku",
            target_os = "horizon",
            target_os = "nto"
        )
    ))]
    let _guard = PIPE_SPAWN_LOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cmd.spawn()
}

#[cfg(unix)]
fn pipe_with_cloexec(nonblocking: bool) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "aix",
        target_os = "espidf",
        target_os = "haiku",
        target_os = "horizon",
        target_os = "nto"
    )))]
    {
        use rustix::pipe::{PipeFlags, pipe_with};

        let mut flags = PipeFlags::CLOEXEC;
        flags.set(PipeFlags::NONBLOCK, nonblocking);
        pipe_with(flags)
    }
    #[cfg(any(
        target_vendor = "apple",
        target_os = "aix",
        target_os = "espidf",
        target_os = "haiku",
        target_os = "horizon",
        target_os = "nto"
    ))]
    {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
        use rustix::io::{FdFlags, fcntl_setfd};

        let guard = PIPE_SPAWN_LOCK
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (rx, tx) = rustix::pipe::pipe()?;
        fcntl_setfd(&rx, FdFlags::CLOEXEC)?;
        fcntl_setfd(&tx, FdFlags::CLOEXEC)?;
        drop(guard);
        if nonblocking {
            for fd in [&rx, &tx] {
                fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)?;
            }
        }
        Ok((rx, tx))
    }
}

#[cfg(unix)]
fn set_nonblocking_fd(file: &std::fs::File) -> std::io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(file).map_err(std::io::Error::from)?;
    rustix::fs::fcntl_setfl(file, flags | rustix::fs::OFlags::NONBLOCK)
        .map_err(std::io::Error::from)
}

#[cfg(not(unix))]
fn set_nonblocking_fd(_file: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

/// What the host keeps per port, all keyed by `port_word.0`. A port's entries
/// leave together, once the port is no longer live or flushing in `PortTable`.
#[derive(Default)]
struct PortStores {
    /// Framing and delivery metadata of the port.
    metas: Mutex<HashMap<u64, PortRuntimeMeta>>,
    /// The term each live port holds for `erlang:port_set_data/2`. A reader clones
    /// the `Arc` and releases the lock before it touches the term. A closed port's
    /// entry is unreachable (its generation is retired).
    data: Mutex<HashMap<u64, Arc<DetachedTerm>>>,
    /// Live `ram_file_drv` ports. The driver owns the state; the entry is weak.
    ram_files: Mutex<HashMap<u64, Weak<Mutex<RamFilePort>>>>,
}

impl PortStores {
    /// Retires `port`'s entries once `port`'s `(local_id, generation)` is no
    /// longer live or flushing in `PortTable`. Metadata leaves only if published.
    fn retire(&self, table: &PortTable, port: RawWord) {
        if table.port_info(port).is_some() {
            return;
        }
        let mut metas = lock_poisoned(&self.metas);
        if metas.get(&port.0).is_some_and(|m| m.published) {
            metas.remove(&port.0);
        }
        drop(metas);
        lock_poisoned(&self.data).remove(&port.0);
        lock_poisoned(&self.ram_files).remove(&port.0);
    }

    /// Drops every entry of a port the caller knows is gone.
    fn forget(&self, port: RawWord) {
        lock_poisoned(&self.metas).remove(&port.0);
        lock_poisoned(&self.data).remove(&port.0);
        lock_poisoned(&self.ram_files).remove(&port.0);
    }
}

/// Blocks until `file` is readable/closed or `cancel_rx` signals cancellation.
/// Returns `true` when `file` should be read and `false` when cancelled.
#[cfg(unix)]
fn wait_readable_or_cancelled(
    file: &std::fs::File,
    cancel_rx: &std::os::fd::OwnedFd,
    cancelled: &AtomicBool,
) -> bool {
    use rustix::event::{PollFd, PollFlags, poll};
    loop {
        if cancelled.load(Ordering::Acquire) {
            return false;
        }
        let mut fds = [
            PollFd::new(file, PollFlags::IN),
            PollFd::new(cancel_rx, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) => {
                if !fds[1].revents().is_empty() || cancelled.load(Ordering::Acquire) {
                    return false;
                }
                let revents = fds[0].revents();
                if revents.contains(PollFlags::NVAL) {
                    return false;
                }
                if !revents.is_empty() {
                    return true;
                }
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return false,
        }
    }
}

#[cfg(unix)]
fn check_fd_access_mode(flags: rustix::fs::OFlags, write: bool) -> std::io::Result<()> {
    use rustix::fs::OFlags;
    let accmode = flags & OFlags::ACCMODE;
    let allowed = if write {
        accmode == OFlags::WRONLY || accmode == OFlags::RDWR
    } else {
        accmode == OFlags::RDONLY || accmode == OFlags::RDWR
    };
    #[cfg(target_os = "linux")]
    let is_path = flags.contains(OFlags::PATH);
    #[cfg(not(target_os = "linux"))]
    let is_path = false;
    if !allowed || is_path {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    }
    Ok(())
}

/// Reopens a pipe/FIFO or non-`/dev/ptmx` character device via `/proc/self/fd/<N>`
/// with `O_NONBLOCK | O_CLOEXEC | O_NOCTTY` so the port holds its own kernel open
/// file description without mutating `O_NONBLOCK` on the caller's inherited fd.
///
/// Inspects the original descriptor's `fcntl(F_GETFL) & O_ACCMODE` first and
/// returns `EBADF` on wrong-direction access so a read-only pipe end can never
/// be reopened writable (and vice versa).
#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn open_private_nonblocking(
    fd: std::os::fd::BorrowedFd<'_>,
    write: bool,
) -> std::io::Result<Option<std::fs::File>> {
    use rustix::fs::{FileType, Mode, OFlags, fcntl_getfl, fstat, major, minor, open};
    use std::os::fd::AsRawFd;

    let orig_flags = fcntl_getfl(fd).map_err(std::io::Error::from)?;
    check_fd_access_mode(orig_flags, write)?;

    let st = fstat(fd).map_err(std::io::Error::from)?;
    match FileType::from_raw_mode(st.st_mode) {
        FileType::Fifo => {}
        FileType::CharacterDevice => {
            // Reopening `/dev/ptmx` (major 5, minor 2) allocates a brand-new PTY
            // pair instead of referencing the existing master.
            if (major(st.st_rdev), minor(st.st_rdev)) == (5, 2) {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }
    let access = if write {
        OFlags::WRONLY
    } else {
        OFlags::RDONLY
    };
    let flags = access | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let owned = match open(path.as_str(), flags, Mode::empty()) {
        Ok(owned) => owned,
        Err(_) => return Ok(None),
    };
    let new_st = fstat(&owned).map_err(std::io::Error::from)?;
    if new_st.st_dev != st.st_dev || new_st.st_ino != st.st_ino || new_st.st_rdev != st.st_rdev {
        return Ok(None);
    }
    Ok(Some(std::fs::File::from(owned)))
}

/// Returns `true` for a Linux anonymous pipe (`PIPEFS_MAGIC`) whose read end is
/// already closed (`POLLERR`), where writes cannot block and fail immediately
/// with `EPIPE`.
#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn is_broken_anonymous_pipe(file: &std::fs::File) -> bool {
    const PIPEFS_MAGIC: i64 = 0x5049_5045;
    let Ok(fs) = rustix::fs::fstatfs(file) else {
        return false;
    };
    if fs.f_type != PIPEFS_MAGIC {
        return false;
    }
    let zero = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut fds = [rustix::event::PollFd::new(
        file,
        rustix::event::PollFlags::OUT,
    )];
    rustix::event::poll(&mut fds, Some(&zero)).is_ok()
        && fds[0].revents().contains(rustix::event::PollFlags::ERR)
}

/// Admits an inherited `{fd, ...}` descriptor once at `open_port` time,
/// selecting an I/O mode without mutating the host's open file description.
///
/// Returns `EBADF` on wrong-direction access and `EINVAL` for unsupported
/// blocking streams (such as a blocking `/dev/ptmx` master descriptor).
#[cfg(unix)]
fn admit_inherited_fd(
    file: std::fs::File,
    write: bool,
) -> std::io::Result<(std::fs::File, InheritedIoMode)> {
    use rustix::fs::{FileType, OFlags, fcntl_getfl, fstat};

    let orig_flags = fcntl_getfl(&file).map_err(std::io::Error::from)?;
    check_fd_access_mode(orig_flags, write)?;

    let st = fstat(&file).map_err(std::io::Error::from)?;
    let kind = FileType::from_raw_mode(st.st_mode);
    if kind == FileType::Socket {
        return Ok((file, InheritedIoMode::SocketDontWait));
    }
    #[cfg(not(target_os = "linux"))]
    if kind == FileType::Fifo {
        let lock = blocking_pipe_lock(&st, write);
        return Ok((file, InheritedIoMode::PollGatedBlocking(lock)));
    }
    if kind == FileType::RegularFile || orig_flags.contains(OFlags::NONBLOCK) {
        return Ok((file, InheritedIoMode::DirectNonblocking));
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        if let Some(nb) = open_private_nonblocking(file.as_fd(), write)? {
            return Ok((nb, InheritedIoMode::DirectNonblocking));
        }
        if write && kind == FileType::Fifo && is_broken_anonymous_pipe(&file) {
            return Ok((file, InheritedIoMode::DirectNonblocking));
        }
    }

    Err(std::io::Error::from_raw_os_error(libc::EINVAL))
}

#[cfg(all(unix, any(not(target_os = "linux"), test)))]
fn blocking_pipe_lock(stat: &rustix::fs::Stat, write: bool) -> Arc<Mutex<()>> {
    type PipeLocks = HashMap<(u64, u64, bool), Weak<Mutex<()>>>;
    static LOCKS: OnceLock<Mutex<PipeLocks>> = OnceLock::new();
    #[allow(clippy::unnecessary_cast)]
    let key = (stat.st_dev as u64, stat.st_ino as u64, write);
    let mut locks = lock_poisoned(LOCKS.get_or_init(Mutex::default));
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

#[cfg(all(unix, any(not(target_os = "linux"), test)))]
fn poll_pipe(
    file: &std::fs::File,
    interest: rustix::event::PollFlags,
) -> std::io::Result<rustix::event::PollFlags> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    let mut fds = [PollFd::new(file, interest)];
    poll(
        &mut fds,
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    )?;
    let ready = fds[0].revents();
    if ready.contains(PollFlags::NVAL) {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    }
    Ok(ready)
}

#[cfg(unix)]
fn read_with_mode(
    file: &mut std::fs::File,
    mode: &InheritedIoMode,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    match mode {
        InheritedIoMode::DirectNonblocking => file.read(buf),
        #[cfg(any(not(target_os = "linux"), test))]
        InheritedIoMode::PollGatedBlocking(lock) => {
            use rustix::event::PollFlags;

            let _guard = lock_poisoned(lock);
            if poll_pipe(file, PollFlags::IN)?
                .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
            {
                file.read(buf)
            } else {
                Err(ErrorKind::WouldBlock.into())
            }
        }
        InheritedIoMode::SocketDontWait => {
            use rustix::io::Errno;
            match rustix::net::recv(&*file, &mut *buf, rustix::net::RecvFlags::DONTWAIT) {
                Ok((n, _)) => Ok(n),
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => {
                    Err(std::io::Error::from(ErrorKind::WouldBlock))
                }
                Err(Errno::INTR) => Err(std::io::Error::from(ErrorKind::Interrupted)),
                Err(e) => Err(std::io::Error::from(e)),
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn open_child_pidfd(os_pid: u32) -> Option<std::os::fd::OwnedFd> {
    let raw = i32::try_from(os_pid).ok()?;
    let pid = rustix::process::Pid::from_raw(raw)?;
    rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::NONBLOCK).ok()
}

/// Waits for `child` to exit naturally or for `closed` / `cancel_rx` to signal.
/// On Linux, blocks in `poll(2)` over `pidfd_open(2)` and `cancel_rx` at 0% CPU
/// with zero polling latency. When `closed` becomes true, returns `None` while
/// keeping `child` intact so the caller can hand it to the shared background reaper.
fn wait_for_natural_exit(
    child: &mut Option<Child>,
    closed: &AtomicBool,
    #[cfg(target_os = "linux")] cancel_rx: Option<&OwnedFd>,
) -> Option<ExitStatus> {
    if closed.load(Ordering::Acquire) {
        return None;
    }
    {
        let child_ref = child.as_mut()?;
        match child_ref.try_wait() {
            Ok(Some(status)) => {
                *child = None;
                return Some(status);
            }
            Ok(None) => {}
            Err(_) => {
                *child = None;
                return None;
            }
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(pidfd) = child.as_ref().and_then(|c| open_child_pidfd(c.id())) {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let fallback_timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        };
        loop {
            if closed.load(Ordering::Acquire) {
                return None;
            }
            let child_ref = child.as_mut()?;
            match child_ref.try_wait() {
                Ok(Some(status)) => {
                    *child = None;
                    return Some(status);
                }
                Ok(None) => {}
                Err(_) => {
                    *child = None;
                    return None;
                }
            }
            let poll_res = if let Some(cancel) = cancel_rx {
                let mut fds = [
                    PollFd::new(&pidfd, PollFlags::IN),
                    PollFd::new(cancel, PollFlags::IN),
                ];
                let res = poll(&mut fds, None);
                if res.is_ok()
                    && fds[1].revents().intersects(
                        PollFlags::IN | PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL,
                    )
                    && closed.load(Ordering::Acquire)
                {
                    return None;
                }
                res
            } else {
                let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
                poll(&mut fds, Some(&fallback_timeout))
            };
            match poll_res {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(_) => break,
            }
        }
    }

    let mut backoff_ms = 1u64;
    loop {
        if closed.load(Ordering::Acquire) {
            return None;
        }
        let child_ref = child.as_mut()?;
        match child_ref.try_wait() {
            Ok(Some(status)) => {
                *child = None;
                return Some(status);
            }
            Ok(None) => {}
            Err(_) => {
                *child = None;
                return None;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms + 1).min(10);
    }
}

/// Parks an `input_failed` reader thread on `cancel_rx` until the port closes,
/// avoiding a busy 10 ms sleep loop while keeping the port open and silent as
/// OTP's `port_inp_failure` does.
fn wait_until_closed_or_cancelled(
    port: RawWord,
    driver: &OsSpawnPortDriver,
    table: &PortTable,
    #[cfg(unix)] cancel_rx: Option<&std::os::fd::OwnedFd>,
) {
    #[cfg(unix)]
    if let Some(cancel) = cancel_rx {
        use rustix::event::{PollFd, PollFlags, poll};
        let mut fds = [PollFd::new(cancel, PollFlags::IN)];
        while !driver.closed.load(Ordering::Acquire) && table.lookup_probe(port).is_alive() {
            match poll(&mut fds, None) {
                Ok(_) => {
                    if fds[0].revents().intersects(
                        PollFlags::IN | PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL,
                    ) {
                        break;
                    }
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
        return;
    }
    while !driver.closed.load(Ordering::Acquire) && table.lookup_probe(port).is_alive() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Shared single-thread background reaper for post-`port_close` child processes
/// that outlive their port (e.g. ignore EOF on stdin), preventing one leaked OS
/// thread per closed port.
struct BackgroundChildReaper {
    pending: Arc<Mutex<Vec<Child>>>,
    #[cfg(target_os = "linux")]
    wake_tx: Option<std::os::fd::OwnedFd>,
    #[cfg(not(target_os = "linux"))]
    cv: Arc<std::sync::Condvar>,
}

fn shared_child_reaper() -> &'static Mutex<Option<BackgroundChildReaper>> {
    static REAPER: OnceLock<Mutex<Option<BackgroundChildReaper>>> = OnceLock::new();
    REAPER.get_or_init(|| Mutex::new(None))
}

#[cfg(target_os = "linux")]
const MAX_REAPER_PIDFDS: usize = 64;

#[cfg(target_os = "linux")]
fn run_background_child_reaper(pending: Arc<Mutex<Vec<Child>>>, wake_rx: std::os::fd::OwnedFd) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut active: Vec<(Child, Option<std::os::fd::OwnedFd>)> = Vec::new();
    let mut drain = [0u8; 64];
    let fallback_timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    loop {
        while matches!(rustix::io::read(&wake_rx, &mut drain), Ok(n) if n > 0) {}
        {
            let mut open_pidfds = active.iter().filter(|(_, p)| p.is_some()).count();
            let mut incoming = lock_poisoned(&pending);
            for mut child in incoming.drain(..) {
                if matches!(child.try_wait(), Ok(None)) {
                    let pidfd = if open_pidfds < MAX_REAPER_PIDFDS {
                        let fd = open_child_pidfd(child.id());
                        if fd.is_some() {
                            open_pidfds += 1;
                        }
                        fd
                    } else {
                        None
                    };
                    active.push((child, pidfd));
                }
            }
        }
        let all_have_pidfd = active.iter().all(|(_, p)| p.is_some());
        let timeout = if active.is_empty() || all_have_pidfd {
            None
        } else {
            Some(&fallback_timeout)
        };
        let mut poll_fds: Vec<PollFd<'_>> = Vec::with_capacity(1 + active.len());
        poll_fds.push(PollFd::new(&wake_rx, PollFlags::IN));
        let mut fd_slots: Vec<usize> = Vec::with_capacity(active.len());
        for (idx, (_, pidfd)) in active.iter().enumerate() {
            if let Some(fd) = pidfd {
                poll_fds.push(PollFd::new(fd, PollFlags::IN));
                fd_slots.push(idx);
            }
        }
        match poll(&mut poll_fds, timeout) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let mut check_flags = vec![false; active.len()];
        for (slot_pos, &active_idx) in fd_slots.iter().enumerate() {
            if !poll_fds[1 + slot_pos].revents().is_empty() {
                check_flags[active_idx] = true;
            }
        }
        for (idx, (_, pidfd)) in active.iter().enumerate() {
            if pidfd.is_none() {
                check_flags[idx] = true;
            }
        }
        let mut write_idx = 0usize;
        for read_idx in 0..active.len() {
            let keep = if check_flags[read_idx] {
                matches!(active[read_idx].0.try_wait(), Ok(None))
            } else {
                true
            };
            if keep {
                if write_idx != read_idx {
                    active.swap(write_idx, read_idx);
                }
                write_idx += 1;
            }
        }
        active.truncate(write_idx);
    }
}

#[cfg(not(target_os = "linux"))]
fn run_background_child_reaper(pending: Arc<Mutex<Vec<Child>>>, cv: Arc<std::sync::Condvar>) {
    let mut active: Vec<Child> = Vec::new();
    loop {
        {
            let mut guard = lock_poisoned(&pending);
            if active.is_empty() {
                while guard.is_empty() {
                    guard = cv
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            } else if guard.is_empty() {
                let (g, _) = cv
                    .wait_timeout(guard, std::time::Duration::from_millis(50))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard = g;
            }
            active.extend(guard.drain(..));
        }
        active.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }
}

/// Reaps `child` immediately if already exited, or hands it off to the single
/// shared background reaper thread so the port reader thread exits at once.
fn reap_child_in_background(mut child: Child) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    let mut guard = lock_poisoned(shared_child_reaper());
    if guard.is_none() {
        let pending = Arc::new(Mutex::new(Vec::new()));
        #[cfg(target_os = "linux")]
        {
            if let Ok((rx, tx)) = rustix::pipe::pipe_with(
                rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
            ) {
                let pending_t = Arc::clone(&pending);
                if std::thread::Builder::new()
                    .name("dreamvm-port-reaper".to_owned())
                    .spawn(move || run_background_child_reaper(pending_t, rx))
                    .is_ok()
                {
                    *guard = Some(BackgroundChildReaper {
                        pending,
                        wake_tx: Some(tx),
                    });
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let cv = Arc::new(std::sync::Condvar::new());
            let pending_t = Arc::clone(&pending);
            let cv_t = Arc::clone(&cv);
            if std::thread::Builder::new()
                .name("dreamvm-port-reaper".to_owned())
                .spawn(move || run_background_child_reaper(pending_t, cv_t))
                .is_ok()
            {
                *guard = Some(BackgroundChildReaper { pending, cv });
            }
        }
    }
    if let Some(reaper) = guard.as_ref() {
        lock_poisoned(&reaper.pending).push(child);
        #[cfg(target_os = "linux")]
        if let Some(ref tx) = reaper.wake_tx {
            let _ = rustix::io::write(tx, &[1]);
        }
        #[cfg(not(target_os = "linux"))]
        reaper.cv.notify_one();
        return;
    }
    drop(guard);
    let _ = child.wait();
}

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
    stdout_opt: Option<std::fs::File>,
    mut child: Option<Child>,
    #[cfg(unix)] cancel_rx: Option<std::os::fd::OwnedFd>,
    #[cfg(unix)] reader_mode: InheritedIoMode,
    driver: Arc<OsSpawnPortDriver>,
    table: Arc<PortTable>,
    trap_host: Arc<DirectoryIoTrapHost>,
    stores: Arc<PortStores>,
    atoms: CorePortAtoms,
    meta: PortRuntimeMeta,
    max_packet_bytes: usize,
) {
    if let Some(mut stdout) = stdout_opt {
        let mut framer = CorePortFramer::with_max_packet_bytes(meta.framing, max_packet_bytes);
        let mut buf = [0u8; 8192];
        // The port's close reason when a packet cannot be buffered.
        let mut framing_failure: Option<u32> = None;
        // The read itself failed, as opposed to reaching end of input.
        let mut input_failed = false;

        loop {
            if driver.reader_cancelled.load(Ordering::Acquire)
                || driver.closed.load(Ordering::Acquire)
            {
                break;
            }
            #[cfg(unix)]
            if let Some(ref cancel) = cancel_rx
                && !wait_readable_or_cancelled(&stdout, cancel, &driver.reader_cancelled)
            {
                break;
            }
            #[cfg(unix)]
            let read_res = read_with_mode(&mut stdout, &reader_mode, &mut buf);
            #[cfg(not(unix))]
            let read_res = stdout.read(&mut buf);
            match read_res {
                Ok(0) => break,
                Ok(n) => {
                    trap_host.dir.statistics.record_io_input(n);
                    if driver.reader_cancelled.load(Ordering::Acquire)
                        || driver.closed.load(Ordering::Acquire)
                    {
                        break;
                    }
                    let Some(chunk) = buf.get(..n) else {
                        break;
                    };
                    let (items, status) = framer.push_bytes(chunk);
                    for item in items {
                        deliver_framed_item(
                            &table,
                            &trap_host,
                            port,
                            item,
                            meta.binary_mode,
                            &atoms,
                        );
                    }
                    if status.is_err() {
                        // DREAM's own packet limit: the port exits `enomem`, the
                        // reason OTP gives when it cannot buffer a packet.
                        framing_failure = Some(atoms.enomem);
                        break;
                    }
                }
                Err(e)
                    if e.kind() == ErrorKind::Interrupted || e.kind() == ErrorKind::WouldBlock =>
                {
                    continue;
                }
                Err(_) => {
                    input_failed = true;
                    break;
                }
            }
        }
        // Close our read end of stdout before closing the port or reaping an
        // outliving child so the child never stalls writing into an unread pipe.
        drop(stdout);
        framer.drop_incomplete_packet();

        if let Some(reason) = framing_failure {
            let _ = table.close_port(port, reason, trap_host.as_ref());
            stores.retire(&table, port);
        } else if input_failed {
            // `port_inp_failure` deselects a descriptor whose read failed and
            // reports through `erl_drv_init_ack`, which does nothing for a port
            // that is already published: the port stays open, silent, until it
            // is closed.
            wait_until_closed_or_cancelled(
                port,
                &driver,
                &table,
                #[cfg(unix)]
                cancel_rx.as_ref(),
            );
            stores.retire(&table, port);
        } else if driver.reader_cancelled.load(Ordering::Acquire)
            || driver.closed.load(Ordering::Acquire)
            || !table.lookup_probe(port).is_alive()
        {
            stores.retire(&table, port);
        } else {
            // `driver_report_exit` precedes `driver_failure_eof`, which flushes
            // the partial line buffer before `eof` or the port's normal exit
            // (`sys_drivers.c` `port_inp_failure`, `io.c` `driver_failure_term`).
            let mut last = Vec::new();
            if meta.exit_status {
                let code = wait_for_natural_exit(
                    &mut child,
                    &driver.closed,
                    #[cfg(target_os = "linux")]
                    cancel_rx.as_ref(),
                )
                .map(exit_status_code)
                .unwrap_or(-1);
                last.push(exit_status_message(port, code, atoms.exit_status));
            }
            last.extend(
                framer
                    .flush_eof()
                    .into_iter()
                    .map(|item| Inbound::framed(port, item, meta.binary_mode, &atoms)),
            );

            if !driver.closed.load(Ordering::Acquire) && table.lookup_probe(port).is_alive() {
                if meta.eof {
                    for msg in last {
                        msg.deliver(&table, &trap_host, port);
                    }
                    let _ = table.push_inbound_status(port, atoms.eof, trap_host.as_ref());
                } else {
                    // End of output closes a port without `eof` at once, even while
                    // the child runs; keep metadata if output is still flushing.
                    // OTP's port is gone by the time its last messages arrive.
                    let normal = DetachedTerm::immediate(RawWord::atom(atoms.normal));
                    let _ = table.close_port_after(port, &normal, trap_host.as_ref(), |words| {
                        for msg in last {
                            msg.deliver_last(words);
                        }
                    });
                    stores.retire(&table, port);
                }
            }
        }
    } else {
        // `[out]`-only port (`opts.read == false`): keep port alive while child runs!
        let exit_opt = wait_for_natural_exit(
            &mut child,
            &driver.closed,
            #[cfg(target_os = "linux")]
            cancel_rx.as_ref(),
        );
        if driver.closed.load(Ordering::Acquire) || !table.lookup_probe(port).is_alive() {
            stores.retire(&table, port);
        } else {
            let status = meta.exit_status.then(|| {
                exit_status_message(
                    port,
                    exit_opt.map_or(-1, exit_status_code),
                    atoms.exit_status,
                )
            });
            if meta.eof {
                if let Some(msg) = status {
                    msg.deliver(&table, &trap_host, port);
                }
            } else {
                let normal = DetachedTerm::immediate(RawWord::atom(atoms.normal));
                let _ = table.close_port_after(port, &normal, trap_host.as_ref(), |words| {
                    if let Some(msg) = status {
                        msg.deliver_last(words);
                    }
                });
                stores.retire(&table, port);
            }
        }
    }

    // Release VM handles before handing off any still-running child to the
    // single shared background reaper so closing ports whose children ignore
    // EOF never leaks one OS thread per closed port.
    drop(driver);
    drop(table);
    drop(trap_host);
    drop(stores);
    if let Some(child) = child {
        reap_child_in_background(child);
    }
}

/// A message a spawned port sends its connected process.
enum Inbound {
    /// A binary-mode `{Port, {data, Binary}}` in the port's packet format.
    Packet(Vec<u8>),
    /// Any other message, with the input bytes it accounts for.
    Message {
        payload: DetachedTerm,
        input: Option<usize>,
    },
}

impl Inbound {
    fn framed(
        port: RawWord,
        item: FramedInboundItem,
        binary_mode: bool,
        atoms: &CorePortAtoms,
    ) -> Self {
        match item {
            FramedInboundItem::Data(bytes) if binary_mode => Self::Packet(bytes),
            FramedInboundItem::Data(bytes) => Self::Message {
                payload: port_data_list_message(port, &bytes, atoms.data),
                input: Some(bytes.len()),
            },
            FramedInboundItem::Line { eol, bytes } => Self::Message {
                payload: port_line_message(port, eol, &bytes, binary_mode, atoms),
                input: Some(bytes.len()),
            },
        }
    }

    fn deliver(self, table: &PortTable, trap_host: &DirectoryIoTrapHost, port: RawWord) {
        let _ = match self {
            Self::Packet(bytes) => table.push_inbound_packet(port, &bytes, trap_host),
            Self::Message { payload, input } => {
                table.push_inbound_message(port, input, payload, trap_host)
            }
        };
    }

    /// Delivers the message as one of a port's last ones, after it has ended.
    fn deliver_last(self, words: &LastWords<'_>) {
        match self {
            Self::Packet(bytes) => words.data(&bytes),
            Self::Message { payload, .. } => words.message(payload),
        }
    }
}

fn deliver_framed_item(
    table: &PortTable,
    trap_host: &DirectoryIoTrapHost,
    port: RawWord,
    item: FramedInboundItem,
    binary_mode: bool,
    atoms: &CorePortAtoms,
) {
    Inbound::framed(port, item, binary_mode, atoms).deliver(table, trap_host, port);
}

/// `{Port, {exit_status, Code}}`.
fn exit_status_message(port: RawWord, code: i32, exit_status_atom: u32) -> Inbound {
    let mut words = Vec::with_capacity_in(6, OriginAlloc::new());
    words.push(RawWord::tuple_header(2));
    words.push(RawWord::atom(exit_status_atom));
    words.push(RawWord::small(i64::from(code)));
    let inner = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0);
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
    Inbound::Message {
        payload,
        input: None,
    }
}

/// Linked-in `ram_file_drv`: runs each `port_command/2` payload as a driver command.
///
/// The replies queue on the shared [`RamFilePort`]; [`CorePortHost::port_command`] delivers
/// them to the owner right after the command returns.
struct RamFileDriver {
    state: Arc<Mutex<RamFilePort>>,
    live_count: Arc<AtomicUsize>,
}

impl RamFileDriver {
    fn new(state: Arc<Mutex<RamFilePort>>, live_count: Arc<AtomicUsize>) -> Self {
        live_count.fetch_add(1, Ordering::AcqRel);
        Self { state, live_count }
    }
}

impl Drop for RamFileDriver {
    fn drop(&mut self) {
        self.live_count.fetch_sub(1, Ordering::AcqRel);
    }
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

/// List-mode `{Port, {data, List}}`.
fn port_data_list_message(port: RawWord, bytes: &[u8], data_atom: u32) -> DetachedTerm {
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
    DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins: Vec::new_in(OriginAlloc::new()),
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
        custody: SlabCustody::default(),
    })
}

/// Line-mode `{Port, {data, {eol | noeol, Line}}}`.
fn port_line_message(
    port: RawWord,
    eol: bool,
    bytes: &[u8],
    binary_mode: bool,
    atoms: &CorePortAtoms,
) -> DetachedTerm {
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
    DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins,
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, outer_idx),
        custody: SlabCustody::default(),
    })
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
    let encoding = crate::native_name::resolve_native_name_encoding();
    // As in `open_port/2`, line buffering and packet width are separate
    // settings: `stream` clears the width only, and they conflict only if both
    // are still set once every option has been read.
    let mut line_bytes: Option<usize> = None;
    let mut packet_bytes: u8 = 0;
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
                line_bytes = Some(512);
            } else if a == port_atoms.stream {
                packet_bytes = 0;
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
                    1 | 2 | 4 => packet_bytes = n as u8,
                    _ => return Err(CorePortErr::BadOpt),
                }
            } else if key == port_atoms.line {
                let Some(n) = val.as_small() else {
                    return Err(CorePortErr::BadOpt);
                };
                let max = usize::try_from(n)
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or(CorePortErr::BadOpt)?;
                line_bytes = Some(max);
            } else if key == port_atoms.cd {
                opts.cd = Some(read_os_bytes(src, val, encoding).ok_or(CorePortErr::BadOpt)?);
            } else if key == port_atoms.arg0 {
                saw_argv = true;
                opts.arg0 = Some(read_os_bytes(src, val, encoding).ok_or(CorePortErr::BadOpt)?);
            } else if key == port_atoms.args {
                saw_argv = true;
                opts.args = read_os_bytes_list(src, val, encoding).ok_or(CorePortErr::BadOpt)?;
            } else if key == port_atoms.env {
                opts.env = read_raw_env_list(src, val, encoding).ok_or(CorePortErr::BadOpt)?;
            } else if key == port_atoms.busy_limits_port {
                if val.as_atom() == Some(port_atoms.disabled) {
                    // `disabled` is the all-ones limit on both sides (`erl_bif_port.c`), which
                    // no pending byte count reaches.
                    opts.high_watermark = usize::MAX;
                    opts.low_watermark = usize::MAX;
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
                    // The pinned OTP clamps `Low` to `High` when `Low > High`.
                    opts.high_watermark = hi;
                    opts.low_watermark = lo.min(hi);
                } else {
                    return Err(CorePortErr::BadOpt);
                }
            } else if key == port_atoms.busy_limits_msgq {
                // Validated like OTP, then ignored: DREAM has no per-port message
                // queue busy state, so the limits have no effect (see the
                // parity gaps reference).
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
    if (line_bytes.is_some() && packet_bytes != 0) || (opts.stderr_to_stdout && !opts.use_stdio) {
        return Err(CorePortErr::BadOpt);
    }
    opts.framing = match (line_bytes, packet_bytes) {
        (Some(max), _) => CorePortFraming::Line(max),
        (None, 0) => CorePortFraming::Stream,
        (None, width) => CorePortFraming::Packet(width),
    };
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
    let cmd = read_os_bytes(src, name_elems[1], encoding).ok_or(CorePortErr::BadArg)?;
    let name = if kind_atom == port_atoms.spawn {
        if saw_argv {
            return Err(CorePortErr::BadArg);
        }
        // A `{spawn, Command}` whose first word names a linked-in driver opens that driver.
        resolve_linked_in_driver(&cmd).unwrap_or(CorePortOpenName::Spawn(cmd))
    } else if kind_atom == port_atoms.spawn_executable {
        CorePortOpenName::SpawnExecutable(cmd)
    } else if kind_atom == port_atoms.spawn_driver {
        if saw_argv {
            return Err(CorePortErr::BadArg);
        }
        // `{spawn_driver, Name}` opens only a loaded driver; with none of that name
        // `erts_open_driver` fails with `BADARG` (`erts/emulator/beam/io.c:580-627`).
        // The VM's loaded drivers are its linked-in ones.
        resolve_linked_in_driver(&cmd).ok_or(CorePortErr::BadArg)?
    } else {
        let _ = atoms;
        return Err(CorePortErr::BadArg);
    };
    Ok((name, opts))
}

/// The linked-in driver an `open_port` command names, as OTP's driver lookup does: the
/// command's first space-delimited word is the driver name and the whole command, byte
/// for byte, is passed to the driver's start callback. `None` means no such driver is
/// linked in.
fn resolve_linked_in_driver(command: &[u8]) -> Option<CorePortOpenName> {
    let word = command.split(|&b| b == b' ').next()?;
    let command = command.to_vec();
    match word {
        b"ram_file_drv" => Some(CorePortOpenName::RamFile(command)),
        b"trace_ip_drv" => Some(CorePortOpenName::TraceIp(command)),
        b"trace_file_drv" => Some(CorePortOpenName::TraceFile(command)),
        b"tcp_inet" => Some(CorePortOpenName::Inet(InetProto::Tcp, command)),
        b"udp_inet" => Some(CorePortOpenName::Inet(InetProto::Udp, command)),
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

/// A program name, argument or directory as the bytes the OS receives, as
/// `erts_convert_filename_to_encoding` makes them: a binary is a raw name, passed as
/// it is up to its first NUL (where the C string ends); a character list is encoded
/// in the native filename encoding and may not hold NUL, or under `latin1` a
/// character above 255. Anything else (an iolist, a bitstring) is `None`.
fn read_os_bytes(
    src: &impl RawWordSource,
    mut cur: RawWord,
    encoding: NativeNameEncoding,
) -> Option<Vec<u8>> {
    if is_boxed_word(cur) {
        // Any heap, reference-counted, or sub binary, including a window that
        // starts between bytes; it must hold a whole number of bytes.
        let (bytes, bit_len) = read_bitstring(src, cur)?;
        if bit_len % 8 != 0 {
            return None;
        }
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        return Some(bytes[..end].to_vec());
    }
    let mut out = Vec::new();
    while is_cons_word(cur) {
        let pair = src.read_tail(cur, TAG_CONS)?.get(..2)?;
        let code = u32::try_from(pair[0].as_small()?)
            .ok()
            .filter(|&c| c != 0)?;
        match encoding {
            NativeNameEncoding::Latin1 => out.push(u8::try_from(code).ok()?),
            NativeNameEncoding::Utf8 => {
                let ch = char::from_u32(code)?;
                out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
        cur = pair[1];
    }
    (cur == RawWord::NIL).then_some(out)
}

/// An environment key or value decoded with `NativeNameEncoding` / raw character
/// lists, rejecting binaries (per OTP `erts_native_filename_need` in `erl_osenv.c`)
/// and embedded NUL bytes instead of truncating.
fn read_env_os_bytes(
    src: &impl RawWordSource,
    cur: RawWord,
    encoding: NativeNameEncoding,
) -> Option<Vec<u8>> {
    if is_boxed_word(cur) {
        return None;
    }
    let bytes = read_os_bytes(src, cur, encoding)?;
    (!bytes.contains(&0)).then_some(bytes)
}

fn read_os_bytes_list(
    src: &impl RawWordSource,
    mut cur: RawWord,
    encoding: NativeNameEncoding,
) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    while is_cons_word(cur) {
        let pair = src.read_tail(cur, TAG_CONS)?.get(..2)?;
        out.push(read_os_bytes(src, pair[0], encoding)?);
        cur = pair[1];
    }
    (cur == RawWord::NIL).then_some(out)
}

/// The OS form of a program name, argument or directory. Unix takes any bytes;
/// elsewhere they must be UTF-8.
fn os_string(bytes: Vec<u8>) -> Result<std::ffi::OsString, CorePortErr> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(std::ffi::OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes)
            .map(std::ffi::OsString::from)
            .map_err(|_| CorePortErr::BadArg)
    }
}

type RawEnvPair = (Vec<u8>, Option<Vec<u8>>);

fn read_raw_env_list(
    src: &impl RawWordSource,
    mut cur: RawWord,
    encoding: NativeNameEncoding,
) -> Option<Vec<RawEnvPair>> {
    let mut out = Vec::new();
    while is_cons_word(cur) {
        let pair = src.read_tail(cur, TAG_CONS)?.get(..2)?;
        let elems = read_tuple_elems(src, pair[0])?;
        if elems.len() != 2 {
            return None;
        }
        let key = read_env_os_bytes(src, elems[0], encoding)?;
        if key.is_empty() || key.contains(&0) || key.contains(&b'=') {
            return None;
        }
        // OTP `erl_bif_port.c:1195`: both `false` and `""` (`[]`) unset the variable.
        let val = if elems[1].as_atom() == Some(ATOM_FALSE) || elems[1] == RawWord::NIL {
            None
        } else if elems[1].as_atom().is_some() {
            return None;
        } else {
            Some(read_env_os_bytes(src, elems[1], encoding)?)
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_actor::io_port_driver::PortDriver;

    fn packet4(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn packet_framer_accepts_coalesced_frames_each_within_the_cap() {
        let mut framer = CorePortFramer::with_max_packet_bytes(CorePortFraming::Packet(4), 4096);
        let chunk = [packet4(&[1; 3000]), packet4(&[2; 3000])].concat();
        let (items, status) = framer.push_bytes(&chunk);
        assert!(status.is_ok());
        assert_eq!(
            items,
            vec![
                FramedInboundItem::Data(vec![1; 3000]),
                FramedInboundItem::Data(vec![2; 3000])
            ]
        );
    }

    #[test]
    fn packet_framer_returns_completed_frames_with_a_later_limit_error() {
        let mut framer = CorePortFramer::with_max_packet_bytes(CorePortFraming::Packet(4), 4096);
        let chunk = [packet4(b"ok"), 0x1000_0000u32.to_be_bytes().to_vec()].concat();
        let (items, status) = framer.push_bytes(&chunk);
        assert_eq!(items, vec![FramedInboundItem::Data(b"ok".to_vec())]);
        assert!(matches!(status, Err(CorePortErr::SystemLimit)));
    }

    fn test_host(max_ports: usize) -> (CorePortHost, RawWord, Arc<PidSlotDirectory>) {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            max_ports,
            4096,
        );
        let (_, owner_pid, _) = dir.reserve_pid_on(0);
        (host, owner_pid, dir)
    }

    #[cfg(unix)]
    fn is_port_closed_msg(sig: &SignalEnvelope, port: RawWord, closed_atom: u32) -> bool {
        let SignalEnvelope::Message { from, payload } = sig else {
            return false;
        };
        let words: &[RawWord] = match payload {
            DetachedTerm::InlineWords { len, words, .. } => &words[..usize::from(*len)],
            DetachedTerm::Slab(slab) => &slab.words,
            DetachedTerm::Immediate(_) => return false,
        };
        *from == port
            && words.len() == 3
            && words[0] == RawWord::tuple_header(2)
            && words[1] == port
            && words[2] == RawWord::atom(closed_atom)
    }

    /// Waits for `{Port, closed}` in `owner`'s mailbox and returns every signal
    /// drained meanwhile. OTP removes the port from the port table before it
    /// sends `{Port, closed}` (`terminate_port`, io.c), so the port leaving
    /// `port_info` does not mean the acknowledgement has arrived yet.
    #[cfg(unix)]
    fn await_port_closed_msg(
        owner: &dreamvm_core_actor::kernel::PidSlot,
        port: RawWord,
        closed_atom: u32,
    ) -> Vec<SignalEnvelope, OriginAlloc<Processes>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut drained = Vec::new_in(OriginAlloc::new());
        loop {
            owner.drain_into(&mut drained);
            if drained
                .iter()
                .any(|sig| is_port_closed_msg(sig, port, closed_atom))
            {
                return drained;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "owner must receive {{Port, closed}}, got {drained:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn spawn_command_port_checks_capacity_before_spawning_child() {
        let (host, owner_pid, _dir) = test_host(1);
        // Fill the single port slot.
        let filler = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                CorePortOpenOpts::default(),
            )
            .expect("filler port");
        let tmp = tempfile::tempdir().expect("tempdir");
        let marker = tmp.path().join("must_not_exist");
        let cmd = format!("touch '{}'", marker.display());
        let err = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::Spawn(cmd.into_bytes()),
                CorePortOpenOpts::default(),
            )
            .expect_err("table at capacity must fail with SystemLimit");
        assert!(matches!(err, CorePortErr::SystemLimit));
        // Wait briefly to confirm no child was spawned in the background.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            !marker.exists(),
            "OS child process must never be spawned when port table is full"
        );
        host.close_port(filler, host.atoms.normal)
            .expect("close filler");
    }

    #[test]
    fn failed_spawn_executable_rolls_back_reserved_port_slot() {
        let (host, owner_pid, _dir) = test_host(1);
        let err = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::SpawnExecutable("/nonexistent/dreamvm-missing-bin".into()),
                CorePortOpenOpts::default(),
            )
            .expect_err("missing executable must fail");
        assert!(matches!(err, CorePortErr::Io(_)));
        assert!(
            host.live_ports().is_empty(),
            "reserved port slot must be released on spawn failure"
        );
        assert!(
            lock_poisoned(&host.stores.metas).is_empty(),
            "metadata must not leak on spawn failure"
        );
        // The freed slot must be reusable immediately.
        let p = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                CorePortOpenOpts::default(),
            )
            .expect("slot reused after rollback");
        host.close_port(p, host.atoms.normal).expect("close");
    }

    #[cfg(unix)]
    #[test]
    fn closing_inherited_input_fd_port_cancels_blocked_reader_and_releases_fd() {
        let (host, owner_pid, _dir) = test_host(8);
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let reader = std::fs::File::from(read_fd.try_clone().expect("dup read fd"));
        let flags_before = rustix::fs::fcntl_getfl(&read_fd).expect("getfl");
        assert!(!flags_before.contains(rustix::fs::OFlags::NONBLOCK));
        let opts = CorePortOpenOpts {
            read: true,
            write: false,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(reader),
                None,
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open fd port with blocking pipe reader");
        assert_eq!(
            rustix::fs::fcntl_getfl(&read_fd).expect("getfl"),
            flags_before
        );
        drop(read_fd);

        // Give the reader thread a moment to park inside poll(2).
        std::thread::sleep(std::time::Duration::from_millis(20));

        // Closing the port must cancel the reader promptly even though `write_fd` is still open.
        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("close fd port");

        // After the reader drops its end, the writer sees ERR on Linux or HUP
        // on Darwin. Darwin needs OUT registered to observe the hangup.
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 500_000_000,
        };
        use rustix::event::{PollFd, PollFlags, poll};
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut fds = [PollFd::new(&write_fd, PollFlags::OUT)];
        while std::time::Instant::now() < deadline {
            poll(&mut fds, Some(&timeout)).expect("poll write_fd");
            if fds[0].revents().intersects(PollFlags::ERR | PollFlags::HUP) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            fds[0].revents().intersects(PollFlags::ERR | PollFlags::HUP),
            "closing inherited input fd port must cancel blocked reader and drop read fd (revents={:?})",
            fds[0].revents()
        );
    }

    #[cfg(unix)]
    fn blocking_pipe_mode(file: &std::fs::File, write: bool) -> InheritedIoMode {
        // Linux normally reopens the pipe. Exercise the poll-gated mode there too.
        #[cfg(target_os = "linux")]
        let mode = InheritedIoMode::PollGatedBlocking(blocking_pipe_lock(
            &rustix::fs::fstat(file).unwrap(),
            write,
        ));
        #[cfg(not(target_os = "linux"))]
        let (_, mode) = admit_inherited_fd(file.try_clone().unwrap(), write).unwrap();
        assert!(matches!(mode, InheritedIoMode::PollGatedBlocking(_)));
        mode
    }

    #[cfg(unix)]
    #[test]
    fn closing_competing_blocking_pipe_readers_cancels_both() {
        use std::sync::{Barrier, mpsc};
        use std::time::Duration;

        let (donor, writer) = pipe_cloexec().unwrap();
        let ready = Arc::new(Barrier::new(2));
        let (read_tx, read_rx) = mpsc::channel();
        let readers = std::array::from_fn::<_, 2, _>(|_| {
            let mut reader = std::fs::File::from(donor.try_clone().unwrap());
            let mode = blocking_pipe_mode(&reader, false);
            let (cancel_rx, cancel_tx) = make_cancel_pipe().unwrap();
            let ready = Arc::clone(&ready);
            let read_tx = read_tx.clone();
            let (done_tx, done_rx) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let cancelled = AtomicBool::new(false);
                assert!(wait_readable_or_cancelled(&reader, &cancel_rx, &cancelled));
                // Both readers observed the same byte before either can read it.
                ready.wait();
                let result = read_with_mode(&mut reader, &mode, &mut [0]);
                read_tx.send(result.map_err(|e| e.kind())).unwrap();
                assert!(!wait_readable_or_cancelled(&reader, &cancel_rx, &cancelled));
                done_tx.send(()).unwrap();
            });
            (cancel_tx, done_rx, worker)
        });

        rustix::io::write(&writer, b"x").unwrap();
        let timeout = Duration::from_secs(2);
        let results = std::array::from_fn::<_, 2, _>(|_| read_rx.recv_timeout(timeout).unwrap());
        assert!(results.contains(&Ok(1)));
        assert!(results.contains(&Err(ErrorKind::WouldBlock)));
        for (cancel, done, worker) in readers {
            drop(cancel);
            done.recv_timeout(timeout).expect("reader cancelled");
            worker.join().unwrap();
        }
        assert!(
            !rustix::fs::fcntl_getfl(&donor)
                .unwrap()
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
    }

    #[cfg(unix)]
    #[test]
    fn closing_competing_blocking_pipe_writers_cancels_both() {
        use rustix::event::PollFlags;
        use rustix::fs::{OFlags, fcntl_getfl};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let (_reader, donor) = pipe_cloexec().unwrap();
        let writers = std::array::from_fn::<_, 2, _>(|_| {
            let mut file = std::fs::File::from(donor.try_clone().unwrap());
            let mode = blocking_pipe_mode(&file, true);
            let (cancel_rx, cancel_tx) = make_cancel_pipe().unwrap();
            let writer = Arc::new(AsyncFdWriter::new(Some(cancel_tx)));
            let worker_writer = Arc::clone(&writer);
            let (tx, rx) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let chunk = vec![b'x'; 2 * 1024 * 1024];
                let result = write_chunk_cancellable(
                    &mut file,
                    &chunk,
                    Some(&cancel_rx),
                    &mode,
                    &worker_writer,
                );
                tx.send(result).unwrap();
            });
            (writer, rx, worker)
        });

        let probe = std::fs::File::from(donor.try_clone().unwrap());
        let timeout = Duration::from_secs(2);
        let deadline = Instant::now() + timeout;
        while poll_pipe(&probe, PollFlags::OUT)
            .unwrap()
            .contains(PollFlags::OUT)
        {
            assert!(Instant::now() < deadline, "writers did not fill pipe");
            std::thread::yield_now();
        }
        for (writer, rx, worker) in writers {
            writer.close();
            assert!(!rx.recv_timeout(timeout).expect("writer cancelled").unwrap());
            worker.join().unwrap();
        }
        assert!(!fcntl_getfl(&donor).unwrap().contains(OFlags::NONBLOCK));
    }

    #[cfg(unix)]
    #[test]
    fn inherited_fd_output_port_writes_without_blocking_caller_and_without_mutating_o_nonblock() {
        let (host, owner_pid, _dir) = test_host(8);
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        // Confirm the pipe starts blocking.
        let flags_before = rustix::fs::fcntl_getfl(&write_fd).expect("getfl");
        assert!(!flags_before.contains(rustix::fs::OFlags::NONBLOCK));
        let dup_write = write_fd.as_fd().try_clone_to_owned().expect("dup");
        let opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(dup_write)),
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open fd output port");

        // Host descriptor must still be blocking (no O_NONBLOCK side effect).
        let flags_after = rustix::fs::fcntl_getfl(&write_fd).expect("getfl");
        assert!(!flags_after.contains(rustix::fs::OFlags::NONBLOCK));

        let res = host
            .port_command(port, owner_pid, Some(b"hello-fd"), 0, &mut Vec::new())
            .expect("port_command");
        assert!(matches!(res, PortCmdResult::SyncOk));

        let mut reader = std::fs::File::from(read_fd);
        let mut buf = [0u8; 8];
        reader
            .read_exact(&mut buf)
            .expect("read from async fd writer");
        assert_eq!(&buf, b"hello-fd");
        host.close_port(port, host.atoms.normal).expect("close");

        // Single in-flight slot delegates subsequent writes back to PortTable.
        let writer = AsyncFdWriter::new(
            #[cfg(unix)]
            None,
        );
        assert!(matches!(
            writer.try_enqueue(b"first"),
            SyncWriteOutcome::Completed
        ));
        assert!(matches!(
            writer.try_enqueue(b"second"),
            SyncWriteOutcome::WouldBlock
        ));
        assert!(lock_poisoned(&writer.state).want_wake);
    }

    /// A driver whose close always flushes, leaving its port closing.
    struct FlushingStubDriver;
    impl PortDriver for FlushingStubDriver {
        fn driver_name(&self) -> &'static str {
            "flushing_stub"
        }
        fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
            SyncWriteOutcome::Completed
        }
        fn flush(&self) -> bool {
            true
        }
        fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
            Err(dreamvm_core_word::ATOM_BADARG)
        }
        fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
            Err(dreamvm_core_word::ATOM_BADARG)
        }
        fn close(&self) {}
    }

    #[test]
    fn flushing_port_retains_metadata_until_finish_close() {
        let (host, owner_pid, _dir) = test_host(8);
        let opts = CorePortOpenOpts {
            parallelism: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .table
            .open_port(
                0,
                owner_pid,
                PortDriverKind::Custom(Box::new(FlushingStubDriver)),
                CoreActorPortConfig::default(),
                host.trap_host.as_ref(),
            )
            .expect("open stub");
        host.record_meta(port, "custom_tcp_name".into(), None, &opts);

        // Close transitions into `closing` because `flush()` returned true.
        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("initiate flushing close");
        assert!(host.table.port_info(port).is_some());
        assert_eq!(
            host.port_name_and_os_pid(port),
            Some((b"custom_tcp_name".to_vec(), None))
        );
        assert!(host.port_parallelism(port));

        // Once finish_close retires the port, port_info becomes None and retire_meta cleans up.
        host.table.finish_close(port, host.trap_host.as_ref());
        assert!(host.table.port_info(port).is_none());
        host.retire_meta(port);
        assert!(!lock_poisoned(&host.stores.metas).contains_key(&port.0));
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn inherited_fd_stolen_readiness_does_not_block_and_cancels_promptly() {
        // 1. Direct stolen-readiness probe on an empty blocking pipe:
        //    admission opens a private nonblocking fd whose read returns
        //    WouldBlock immediately without setting O_NONBLOCK on the caller fd.
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let caller_read = read_fd.as_fd().try_clone_to_owned().expect("dup read");
        let flags_before = rustix::fs::fcntl_getfl(&caller_read).expect("getfl");
        assert!(!flags_before.contains(rustix::fs::OFlags::NONBLOCK));

        let (mut admitted_read, mode) =
            admit_inherited_fd(std::fs::File::from(read_fd), false).expect("admit pipe reader");
        assert!(matches!(mode, InheritedIoMode::DirectNonblocking));
        let (tx, rx) = std::sync::mpsc::channel();
        let probe_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 16];
            let res = read_with_mode(&mut admitted_read, &mode, &mut buf);
            let _ = tx.send(res.map_err(|e| e.kind()));
        });
        let outcome = rx.recv_timeout(std::time::Duration::from_millis(250));
        if outcome.is_err() {
            // Unblock the thread if reading regressed to blocking.
            let _ = rustix::io::write(&write_fd, b"x");
        }
        let res = outcome.expect("admitted pipe read must return WouldBlock promptly, not block");
        assert_eq!(res, Err(ErrorKind::WouldBlock));
        probe_thread.join().expect("probe thread joined");
        let flags_after = rustix::fs::fcntl_getfl(&caller_read).expect("getfl");
        assert!(!flags_after.contains(rustix::fs::OFlags::NONBLOCK));

        // 2. End-to-end duplicate-pipe competing-reader + cancel test:
        //    a competing reader steals bytes from a dup'd read fd while the port
        //    reader races on poll/read, then port_close must still exit promptly.
        let (host, owner_pid, _dir) = test_host(8);
        let (r_fd, w_fd) = pipe_cloexec().expect("pipe2");
        let competing_r = r_fd.as_fd().try_clone_to_owned().expect("dup read fd");
        let opts = CorePortOpenOpts {
            read: true,
            write: false,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(std::fs::File::from(r_fd)),
                None,
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open fd port");

        let stop_stealer = Arc::new(AtomicBool::new(false));
        let stop_stealer_bg = Arc::clone(&stop_stealer);
        let stealer = std::thread::spawn(move || {
            let (mut f, stealer_mode) = admit_inherited_fd(std::fs::File::from(competing_r), false)
                .expect("admit competing reader");
            let mut b = [0u8; 1];
            while !stop_stealer_bg.load(Ordering::Acquire) {
                match read_with_mode(&mut f, &stealer_mode, &mut b) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::yield_now();
                    }
                    Err(_) => break,
                }
            }
        });

        for _ in 0..64 {
            let _ = rustix::io::write(&w_fd, b"z");
            std::thread::yield_now();
        }
        stop_stealer.store(true, Ordering::Release);
        stealer.join().expect("stealer joined");

        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("close fd port");

        // Once the port reader exits and drops its read end, polling `w_fd`
        // reports `PollFlags::ERR` without writing any wake byte.
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 500_000_000,
        };
        let mut fds = [rustix::event::PollFd::new(
            &w_fd,
            rustix::event::PollFlags::empty(),
        )];
        let ready = rustix::event::poll(&mut fds, Some(&timeout)).expect("poll w_fd");
        assert!(
            ready > 0 && fds[0].revents().contains(rustix::event::PollFlags::ERR),
            "port reader must exit promptly after stolen readiness + close (ready={ready}, revents={:?})",
            fds[0].revents()
        );
    }

    #[cfg(unix)]
    #[test]
    fn inherited_fd_writer_closes_port_with_epipe_on_first_broken_pipe_write() {
        let (host, owner_pid, dir) = test_host(8);
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        // Drop the read end before the first write so the first write fails with EPIPE.
        drop(read_fd);

        let opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(write_fd)),
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open fd writer port");

        // Send only ONE write; with no second write queued, the port must close with `epipe`.
        let res = host
            .port_command(port, owner_pid, Some(b"boom"), 0, &mut Vec::new())
            .expect("first port_command accepted");
        assert!(matches!(res, PortCmdResult::SyncOk));

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while host.table.port_info(port).is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            host.table.port_info(port).is_none(),
            "broken inherited pipe must close port after first EPIPE write"
        );

        let epipe_atom = host.atom_table.intern("epipe");
        let (_, _, slot_idx) = owner_pid.as_pid().expect("owner pid");
        let slot = dir.shards[0].slot_arc(slot_idx).expect("owner slot");
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        let saw_epipe = drained.iter().any(|sig| {
            matches!(
                sig,
                SignalEnvelope::Exit { from, reason, .. }
                    if *from == port && reason.as_atom() == Some(epipe_atom)
            )
        });
        assert!(
            saw_epipe,
            "owner must receive port exit with POSIX `epipe`, got {drained:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn inherited_fd_writer_normal_close_drains_accepted_backlog() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            8,
            1 << 20,
        );
        let (_, owner_pid, _) = dir.reserve_pid_on(0);
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(write_fd)),
                0,
                owner_pid,
                CoreActorPortConfig {
                    high_watermark: 1 << 20,
                    low_watermark: 1 << 19,
                    ..CoreActorPortConfig::default()
                },
                &opts,
            )
            .expect("open fd writer port");

        // Chunk 1 exceeds the pipe buffer so the writer thread blocks inside `write_all`,
        // forcing chunk 2 into PortTable's pending_queue while chunk 1 is still in flight.
        let chunk1 = vec![b'A'; 256 * 1024];
        let chunk2 = b"TAIL-BACKLOG-CHUNK".to_vec();
        let expected_len = chunk1.len() + chunk2.len();

        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk1), 0, &mut Vec::new())
                .expect("chunk1"),
            PortCmdResult::SyncOk
        ));
        // Wait briefly so chunk1 is actively writing in the background writer thread.
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk2), 0, &mut Vec::new())
                .expect("chunk2"),
            PortCmdResult::QueuedAsync { .. }
        ));

        // Normal close must keep both chunk1 and chunk2 eligible to drain!
        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("normal close");

        // Now drain the pipe from the reader side and verify every accepted byte arrives.
        let mut reader = std::fs::File::from(read_fd);
        let mut received = Vec::with_capacity(expected_len);
        let mut buf = [0u8; 8192];
        while received.len() < expected_len {
            let n = reader.read(&mut buf).expect("read drained bytes");
            assert!(n > 0, "pipe closed before draining accepted backlog");
            received.extend_from_slice(&buf[..n]);
        }
        assert_eq!(&received[..chunk1.len()], chunk1.as_slice());
        assert_eq!(&received[chunk1.len()..], chunk2.as_slice());

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while host.table.port_info(port).is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            host.table.port_info(port).is_none(),
            "flushing inherited writer port must retire once backlog finishes draining"
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_drain_thread_spawn_closes_port_instead_of_stranding_busy_queue() {
        let (host, owner_pid, dir) = test_host(8);
        let (_read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let write_file = std::fs::File::from(write_fd);
        set_nonblocking_fd(&write_file).expect("nonblock");

        // Fill the pipe buffer so the next nonblocking write returns WouldBlock.
        let filler = [0u8; 4096];
        loop {
            match (&write_file).write(&filler) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("unexpected pipe fill error: {e}"),
            }
        }

        let drv = Arc::new(OsSpawnPortDriver::new(
            "spawn",
            true,
            host.atoms.ebadf,
            None,
            None,
        ));
        drv.fail_drain_spawn.store(true, Ordering::Release);
        *lock_poisoned(&drv.stdin) = Some(Arc::new(write_file));

        let reservation = host.table.reserve_port(0, owner_pid).expect("reserve");
        let port = reservation.port();
        let _ = drv.drain.set(WriteDrain {
            port,
            table: Arc::downgrade(&host.table),
            host: Arc::downgrade(&host.trap_host),
            stores: Arc::downgrade(&host.stores),
            atom_table: Arc::clone(&host.atom_table),
            closed_atom: host.atoms.closed,
        });
        let port = reservation
            .publish(
                PortDriverKind::Custom(Box::new(OsSpawnDriverRef(Arc::clone(&drv)))),
                CoreActorPortConfig {
                    high_watermark: 16,
                    low_watermark: 8,
                    ..CoreActorPortConfig::default()
                },
                host.trap_host.as_ref(),
            )
            .expect("publish");

        // Writing onto the full pipe triggers WouldBlock -> request_drain fails ->
        // port must close immediately rather than stranding bytes on a busy port.
        let _ = host.port_command(port, owner_pid, Some(&[b'x'; 64]), 0, &mut Vec::new());
        assert!(
            host.table.port_info(port).is_none(),
            "failed drain thread launch must close the port rather than stranding a busy queue"
        );
        let eagain_atom = host.atom_table.intern("eagain");
        let (_, _, slot_idx) = owner_pid.as_pid().expect("owner pid");
        let slot = dir.shards[0].slot_arc(slot_idx).expect("owner slot");
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        assert!(
            drained.iter().any(|sig| matches!(
                sig,
                SignalEnvelope::Exit { from, reason, .. }
                    if *from == port && reason.as_atom() == Some(eagain_atom)
            )),
            "failed drain spawn must propagate OS errno atom on exit, got {drained:?}"
        );
    }

    #[test]
    fn open_port_rejects_invalid_packet_framing_widths() {
        let (host, owner_pid, _dir) = test_host(8);
        for invalid in [0u8, 3, 5, 8, 255] {
            let opts = CorePortOpenOpts {
                framing: CorePortFraming::Packet(invalid),
                ..CorePortOpenOpts::default()
            };
            let err = host
                .open_port(
                    0,
                    owner_pid,
                    CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                    opts,
                )
                .expect_err("invalid packet width must return BadOpt");
            assert!(
                matches!(err, CorePortErr::BadOpt),
                "width {invalid} returned {err:?}"
            );
        }
        assert!(host.live_ports().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn inherited_socket_stolen_readiness_does_not_block() {
        // Admission uses MSG_DONTWAIT without changing the open file description.
        let (sock_a, sock_b) = std::os::unix::net::UnixStream::pair().expect("unix socketpair");
        assert!(
            !rustix::fs::fcntl_getfl(&sock_a)
                .expect("sock getfl")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
        let (mut sock_file, sock_mode) =
            admit_inherited_fd(std::fs::File::from(OwnedFd::from(sock_a)), false)
                .expect("admit unix socket");
        assert!(matches!(sock_mode, InheritedIoMode::SocketDontWait));
        let (tx, rx) = std::sync::mpsc::channel();
        let sock_probe = std::thread::spawn(move || {
            let mut buf = [0u8; 16];
            let _ =
                tx.send(read_with_mode(&mut sock_file, &sock_mode, &mut buf).map_err(|e| e.kind()));
        });
        let sock_res = rx
            .recv_timeout(std::time::Duration::from_millis(250))
            .expect("socket nonblocking read must return WouldBlock promptly");
        assert_eq!(sock_res, Err(ErrorKind::WouldBlock));
        sock_probe.join().expect("sock probe joined");
        drop(sock_b);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn inherited_socket_writer_leaves_donor_nosigpipe_unchanged() {
        use rustix::net::sockopt::{set_socket_nosigpipe, socket_nosigpipe};

        let (donor, peer) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        set_socket_nosigpipe(&donor, false).expect("clear SO_NOSIGPIPE on donor");
        let file = std::fs::File::from(OwnedFd::from(donor.try_clone().expect("dup socket")));
        let (mut file, mode) = admit_inherited_fd(file, true).expect("admit socket writer");
        assert!(matches!(mode, InheritedIoMode::SocketDontWait));
        assert!(!socket_nosigpipe(&donor).expect("donor SO_NOSIGPIPE"));

        drop(peer);
        let err = write_chunk_cancellable(&mut file, b"x", None, &mode, &AsyncFdWriter::new(None))
            .expect_err("closed peer");
        assert_eq!(err.kind(), ErrorKind::BrokenPipe);
        assert!(!socket_nosigpipe(&donor).expect("donor SO_NOSIGPIPE"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inherited_pty_stolen_readiness_does_not_block_and_cancels_promptly() {
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

        // Real Linux PTY slave stolen-readiness probe + competing-reader cancellation test:
        //    admission reopens `/dev/pts/N` privately with `O_NONBLOCK` so stolen
        //    readiness returns `WouldBlock` without blocking or mutating `O_NONBLOCK`.
        let Ok(master) = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
        else {
            // Skip PTY portion only if the container disallows /dev/ptmx.
            return;
        };
        grantpt(&master).expect("grantpt");
        unlockpt(&master).expect("unlockpt");
        let slave_path = ptsname(&master, Vec::new()).expect("ptsname");
        let slave_path_str = slave_path.to_str().expect("utf8 slave path");
        let slave_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(slave_path_str)
            .expect("open pty slave");
        let mut termios = rustix::termios::tcgetattr(&slave_file).expect("tcgetattr");
        termios.make_raw();
        rustix::termios::tcsetattr(&slave_file, rustix::termios::OptionalActions::Now, &termios)
            .expect("tcsetattr raw");
        assert!(
            !rustix::fs::fcntl_getfl(&slave_file)
                .expect("pty getfl")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );

        // Deterministic stolen-byte check after `poll(2)` reports readiness:
        // write one byte to master, observe `POLLIN` on the slave, steal the
        // byte from a duplicate fd, then verify reading the admitted private
        // nonblocking slave returns `WouldBlock` without mutating `O_NONBLOCK`.
        rustix::io::write(&master, b"s").expect("write pty byte");
        let mut poll_fds = [rustix::event::PollFd::new(
            &slave_file,
            rustix::event::PollFlags::IN,
        )];
        let poll_timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 250_000_000,
        };
        assert_eq!(
            rustix::event::poll(&mut poll_fds, Some(&poll_timeout)).expect("poll pty slave"),
            1
        );
        assert!(poll_fds[0].revents().contains(rustix::event::PollFlags::IN));

        let mut stealer_slave = slave_file.try_clone().expect("dup slave for stealer");
        let mut stolen = [0u8; 1];
        assert_eq!(stealer_slave.read(&mut stolen).expect("steal byte"), 1);
        assert_eq!(&stolen, b"s");
        drop(stealer_slave);

        let (mut direct_slave, direct_mode) =
            admit_inherited_fd(slave_file.try_clone().expect("clone slave"), false)
                .expect("admit pty slave");
        assert!(matches!(direct_mode, InheritedIoMode::DirectNonblocking));
        let (ptx, prx) = std::sync::mpsc::channel();
        let pty_probe = std::thread::spawn(move || {
            let mut buf = [0u8; 16];
            let _ = ptx.send(
                read_with_mode(&mut direct_slave, &direct_mode, &mut buf).map_err(|e| e.kind()),
            );
        });
        let pty_outcome = prx.recv_timeout(std::time::Duration::from_millis(250));
        if pty_outcome.is_err() {
            let _ = rustix::io::write(&master, b"x");
        }
        assert_eq!(
            pty_outcome
                .expect("PTY admitted read must return WouldBlock promptly after stolen byte"),
            Err(ErrorKind::WouldBlock)
        );
        pty_probe.join().expect("pty probe joined");
        assert!(
            !rustix::fs::fcntl_getfl(&slave_file)
                .expect("pty getfl after")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );

        // End-to-end PTY port: verify data read via `FIONREAD > 0` and prompt
        // reader cancellation on `port_close` without writing any wake byte.
        let (host, owner_pid, dir) = test_host(8);
        let opts = CorePortOpenOpts {
            read: true,
            write: false,
            binary_mode: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(slave_file),
                None,
                0,
                owner_pid,
                CoreActorPortConfig {
                    active_mode: ActiveMode::True,
                    ..CoreActorPortConfig::default()
                },
                &opts,
            )
            .expect("open pty fd port");

        rustix::io::write(&master, b"hi").expect("write pty payload");
        let (_, _, owner_slot_idx) = owner_pid.as_pid().expect("owner pid");
        let owner_slot = dir.shards[0].slot_arc(owner_slot_idx).expect("owner slot");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut got_data = false;
        while !got_data && std::time::Instant::now() < deadline {
            let mut drained = Vec::new_in(OriginAlloc::new());
            owner_slot.drain_into(&mut drained);
            if drained
                .iter()
                .any(|sig| matches!(sig, SignalEnvelope::Message { from, .. } if *from == port))
            {
                got_data = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(got_data, "PTY port must deliver bytes via FIONREAD path");

        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("close pty fd port");

        // Once the port reader exits and drops the last slave fd, polling `master`
        // reports `POLLHUP` without needing any wake byte.
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 500_000_000,
        };
        let mut fds = [rustix::event::PollFd::new(
            &master,
            rustix::event::PollFlags::IN,
        )];
        let ready = rustix::event::poll(&mut fds, Some(&timeout)).expect("poll pty master");
        assert!(
            ready > 0 && fds[0].revents().contains(rustix::event::PollFlags::HUP),
            "PTY port reader must exit promptly on close (ready={ready}, revents={:?})",
            fds[0].revents()
        );
        drop(master);

        // Verify PTY EOF (`POLLHUP` with `FIONREAD == 0`) exits cleanly instead of spinning.
        let master2 = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
            .expect("openpt2");
        grantpt(&master2).expect("grantpt2");
        unlockpt(&master2).expect("unlockpt2");
        let slave2_path = ptsname(&master2, Vec::new()).expect("ptsname2");
        let slave2 = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(slave2_path.to_str().expect("utf8 slave2 path"))
            .expect("open pty slave2");
        let port2 = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(slave2),
                None,
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open pty2 fd port");
        drop(master2);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while host.table.port_info(port2).is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            host.table.port_info(port2).is_none(),
            "closing PTY master must terminate non-eof port promptly without spinning on FIONREAD==0"
        );

        // 3. Canonical PTY VEOF (Ctrl-D on empty line) must return Ok(0) and deliver `{Port, eof}`
        //    instead of spinning on `FIONREAD == 0`, while keeping caller's fd blocking.
        let master3 = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
            .expect("openpt3");
        grantpt(&master3).expect("grantpt3");
        unlockpt(&master3).expect("unlockpt3");
        let slave3_path = ptsname(&master3, Vec::new()).expect("ptsname3");
        let slave3 = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(slave3_path.to_str().expect("utf8 slave3 path"))
            .expect("open pty slave3");
        // Keep a caller reference to verify its open file description never gets O_NONBLOCK.
        let caller_slave3 = slave3.try_clone().expect("clone caller slave3");
        assert!(
            !rustix::fs::fcntl_getfl(&caller_slave3)
                .expect("caller slave3 getfl before")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
        let eof_opts = CorePortOpenOpts {
            read: true,
            write: false,
            binary_mode: true,
            eof: true,
            ..CorePortOpenOpts::default()
        };
        let port3 = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(slave3),
                None,
                0,
                owner_pid,
                CoreActorPortConfig {
                    active_mode: ActiveMode::True,
                    ..CoreActorPortConfig::default()
                },
                &eof_opts,
            )
            .expect("open canonical pty eof port");

        // Drain any stale signals before sending canonical VEOF (`Ctrl-D` = 0x04).
        let mut stale = Vec::new_in(OriginAlloc::new());
        owner_slot.drain_into(&mut stale);
        rustix::io::write(&master3, &[0x04]).expect("write canonical VEOF");

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut saw_eof = false;
        while !saw_eof && std::time::Instant::now() < deadline {
            let mut drained = Vec::new_in(OriginAlloc::new());
            owner_slot.drain_into(&mut drained);
            if drained.iter().any(|sig| {
                matches!(
                    sig,
                    SignalEnvelope::Message { from, payload }
                        if *from == port3 && {
                            let words: &[RawWord] = match payload {
                                DetachedTerm::InlineWords { len, words, .. } => {
                                    &words[..usize::from(*len)]
                                }
                                DetachedTerm::Slab(slab) => &slab.words,
                                DetachedTerm::Immediate(_) => &[],
                            };
                            words.len() == 3
                                && words[0] == RawWord::tuple_header(2)
                                && words[1] == port3
                                && words[2] == RawWord::atom(host.atoms.eof)
                        }
                )
            }) {
                saw_eof = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            saw_eof,
            "canonical PTY Ctrl-D (VEOF) must deliver {{Port, eof}} instead of spinning"
        );
        assert!(
            !rustix::fs::fcntl_getfl(&caller_slave3)
                .expect("caller slave3 getfl after")
                .contains(rustix::fs::OFlags::NONBLOCK),
            "reopening PTY privately must never mutate O_NONBLOCK on caller's descriptor"
        );
        host.port_close(port3, owner_pid, &mut Vec::new())
            .expect("close pty3");
        drop(caller_slave3);
        drop(master3);
    }

    #[cfg(unix)]
    #[test]
    fn blocking_pipe_writer_cancels_on_immediate_close_and_exits_on_host_drop() {
        // 1. Full blocking pipe: immediate close (`kill` / `close_port_now`) must
        //    unblock the writer without mutating caller O_NONBLOCK and close the
        //    write end (`POLLHUP` observed on read end).
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            8,
            1 << 20,
        );
        let (_, owner_pid, _) = dir.reserve_pid_on(0);
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let caller_write = write_fd.as_fd().try_clone_to_owned().expect("dup write_fd");
        assert!(
            !rustix::fs::fcntl_getfl(&caller_write)
                .expect("caller write getfl before")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
        let opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(write_fd)),
                0,
                owner_pid,
                CoreActorPortConfig {
                    high_watermark: 1 << 20,
                    low_watermark: 1 << 19,
                    ..CoreActorPortConfig::default()
                },
                &opts,
            )
            .expect("open blocking pipe writer port");

        // Drop the caller's duplicate after verifying O_NONBLOCK stayed clear so
        // the port's writer thread holds the sole write end of the pipe.
        assert!(
            !rustix::fs::fcntl_getfl(&caller_write)
                .expect("caller write getfl after")
                .contains(rustix::fs::OFlags::NONBLOCK),
            "private writer reopen must not set O_NONBLOCK on caller's descriptor"
        );
        drop(caller_write);

        // Exceed pipe buffer capacity so the writer blocks awaiting POLLOUT.
        let big = vec![b'W'; 256 * 1024];
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&big), 0, &mut Vec::new())
                .expect("port_command big"),
            PortCmdResult::SyncOk
        ));
        std::thread::sleep(std::time::Duration::from_millis(20));

        // Immediate close (`close_port_now`) must cancel the blocked writer and drop its fd.
        let killed = DetachedTerm::immediate(RawWord::atom(host.trap_host.dir.atom_killed));
        host.table
            .close_port_now(port, &killed, host.trap_host.as_ref())
            .expect("immediate close");

        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 500_000_000,
        };
        // Poll with empty interest mask so `poll(2)` wakes only on `POLLHUP`
        // (write end closed) rather than immediately on the buffered `POLLIN` bytes.
        let mut fds = [rustix::event::PollFd::new(
            &read_fd,
            rustix::event::PollFlags::empty(),
        )];
        let ready = rustix::event::poll(&mut fds, Some(&timeout)).expect("poll read_fd");
        assert!(
            ready > 0 && fds[0].revents().contains(rustix::event::PollFlags::HUP),
            "immediate close on full blocking pipe must unblock writer and trigger POLLHUP (ready={ready}, revents={:?})",
            fds[0].revents()
        );
        drop(read_fd);
        drop(host);

        // 2. Dropping `CorePortHost` with an idle `AsyncFdWriter` parked in `cv.wait`
        //    must wake the writer so it exits and drops its write fd (`POLLHUP`).
        let (host2, owner_pid2, _dir2) = test_host(8);
        let (read_fd2, write_fd2) = pipe_cloexec().expect("pipe2");
        let _idle_port = host2
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(write_fd2)),
                0,
                owner_pid2,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open idle fd writer port");
        drop(host2);

        let mut fds2 = [rustix::event::PollFd::new(
            &read_fd2,
            rustix::event::PollFlags::IN,
        )];
        let ready2 = rustix::event::poll(&mut fds2, Some(&timeout)).expect("poll read_fd2");
        assert!(
            ready2 > 0 && fds2[0].revents().contains(rustix::event::PollFlags::HUP),
            "dropping CorePortHost must wake idle writer and close write fd (ready={ready2}, revents={:?})",
            fds2[0].revents()
        );
    }

    #[cfg(unix)]
    #[test]
    fn spawned_port_close_returns_without_waiting_and_worker_thread_reaps_child() {
        let (host, owner_pid, _dir) = test_host(8);
        let port = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::Spawn("sleep 0.25".into()),
                CorePortOpenOpts::default(),
            )
            .expect("open sleep port");
        let (_, os_pid_opt) = host
            .port_name_and_os_pid(port)
            .expect("live port has os_pid");
        let raw_pid = os_pid_opt.expect("spawned child os_pid");

        // Closing the port on the caller/scheduler thread must return
        // immediately without blocking in `Child::wait()` (even while the
        // child outlives its port).
        let started = std::time::Instant::now();
        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("close spawned port");
        let close_elapsed = started.elapsed();
        assert!(
            close_elapsed < std::time::Duration::from_millis(120),
            "port_close must not block scheduler in Child::wait(), took {close_elapsed:?}"
        );

        // Dropping the host must also return promptly while the worker thread
        // retains sole `Child` custody and reaps it once it exits.
        let drop_started = std::time::Instant::now();
        drop(host);
        assert!(
            drop_started.elapsed() < std::time::Duration::from_millis(120),
            "dropping CorePortHost must not block scheduler in Child::wait()"
        );

        let pid = rustix::process::Pid::from_raw(raw_pid as i32).expect("valid pid");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while rustix::process::test_kill_process(pid).is_ok()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH),
            "OS port worker thread must reap outliving Child so no zombie remains"
        );
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn open_private_nonblocking_rejects_wrong_direction_pipe_with_ebadf() {
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");

        // A read-only pipe end must never be reopened writable, and a
        // write-only pipe end must never be reopened readable.
        let err_r_as_w = open_private_nonblocking(read_fd.as_fd(), true)
            .expect_err("read-only pipe end must reject write reopen");
        assert_eq!(err_r_as_w.raw_os_error(), Some(libc::EBADF));

        let err_w_as_r = open_private_nonblocking(write_fd.as_fd(), false)
            .expect_err("write-only pipe end must reject read reopen");
        assert_eq!(err_w_as_r.raw_os_error(), Some(libc::EBADF));

        // End-to-end `open_fd_port_with_files` admission rejects wrong-direction
        // descriptors with `EBADF` without leaking a port slot.
        let (host, owner_pid, _dir) = test_host(8);
        let write_opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let err = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(
                    read_fd.as_fd().try_clone_to_owned().expect("dup read"),
                )),
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &write_opts,
            )
            .expect_err("read-only pipe end passed as writer must fail admission");
        match err {
            CorePortErr::Io(io_err) => assert_eq!(io_err.raw_os_error(), Some(libc::EBADF)),
            other => panic!("expected EBADF Io error, got {other:?}"),
        }

        let read_opts = CorePortOpenOpts {
            read: true,
            write: false,
            ..CorePortOpenOpts::default()
        };
        let err = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(std::fs::File::from(
                    write_fd.as_fd().try_clone_to_owned().expect("dup write"),
                )),
                None,
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &read_opts,
            )
            .expect_err("write-only pipe end passed as reader must fail admission");
        match err {
            CorePortErr::Io(io_err) => assert_eq!(io_err.raw_os_error(), Some(libc::EBADF)),
            other => panic!("expected EBADF Io error, got {other:?}"),
        }
        assert!(host.live_ports().is_empty());
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn blocking_dev_ptmx_master_is_rejected_at_fd_port_admission_with_einval() {
        use rustix::pty::{OpenptFlags, openpt};

        let Ok(master) = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
        else {
            // Skip only if the container disallows opening /dev/ptmx.
            return;
        };
        assert!(
            !rustix::fs::fcntl_getfl(&master)
                .expect("ptmx getfl")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );

        let (host, owner_pid, _dir) = test_host(8);
        let read_opts = CorePortOpenOpts {
            read: true,
            write: false,
            ..CorePortOpenOpts::default()
        };
        let err = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(std::fs::File::from(
                    master.as_fd().try_clone_to_owned().expect("dup ptmx"),
                )),
                None,
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &read_opts,
            )
            .expect_err("blocking /dev/ptmx reader must be rejected with EINVAL");
        match err {
            CorePortErr::Io(io_err) => assert_eq!(io_err.raw_os_error(), Some(libc::EINVAL)),
            other => panic!("expected EINVAL Io error, got {other:?}"),
        }

        let write_opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let err = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(
                    master.as_fd().try_clone_to_owned().expect("dup ptmx"),
                )),
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &write_opts,
            )
            .expect_err("blocking /dev/ptmx writer must be rejected with EINVAL");
        match err {
            CorePortErr::Io(io_err) => assert_eq!(io_err.raw_os_error(), Some(libc::EINVAL)),
            other => panic!("expected EINVAL Io error, got {other:?}"),
        }
        assert!(host.live_ports().is_empty());

        // An already-O_NONBLOCK `/dev/ptmx` master does not require mutating host
        // flags and is admitted cleanly.
        let nb_master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
            .expect("open second ptmx");
        let nb_file = std::fs::File::from(nb_master);
        set_nonblocking_fd(&nb_file).expect("set O_NONBLOCK on second ptmx");
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(nb_file),
                None,
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &read_opts,
            )
            .expect("already-O_NONBLOCK /dev/ptmx is admitted");
        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("close nonblocking ptmx port");
    }

    #[cfg(unix)]
    #[test]
    fn duplex_fd_port_input_eof_while_flushing_preserves_metadata_until_retirement() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            8,
            1 << 20,
        );
        let (_, owner_pid, _) = dir.reserve_pid_on(0);
        let (_, other_pid, _) = dir.reserve_pid_on(0);

        // 1. An unpublished reservation's metadata must survive an unrelated
        //    `on_linked_process_exit` sweep until publication succeeds.
        let other_port = host
            .open_port(
                0,
                other_pid,
                CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                CorePortOpenOpts::default(),
            )
            .expect("open other port");
        let reservation = host.table.reserve_port(0, owner_pid).expect("reserve");
        let reserved_port = reservation.port();
        host.record_reserved_meta(
            reserved_port,
            "0/1".into(),
            None,
            &CorePortOpenOpts::default(),
        );
        let normal = DetachedTerm::immediate(RawWord::atom(host.atoms.normal));
        assert_eq!(host.on_linked_process_exit(other_pid, &normal), 1);
        assert!(host.table.port_info(other_port).is_none());
        assert!(
            lock_poisoned(&host.stores.metas).contains_key(&reserved_port.0),
            "unpublished reservation metadata must not be evicted by unrelated process exit"
        );
        let published_port = reservation
            .publish(
                PortDriverKind::Custom(Box::new(RamFileDriver::new(
                    Arc::new(Mutex::new(RamFilePort::new(true))),
                    Arc::clone(&host.ram_file_count),
                ))),
                CoreActorPortConfig::default(),
                host.trap_host.as_ref(),
            )
            .expect("publish reserved port");
        host.mark_meta_published(published_port);
        assert_eq!(
            host.port_name_and_os_pid(published_port),
            Some((b"0/1".to_vec(), None))
        );
        host.port_close(published_port, owner_pid, &mut Vec::new())
            .expect("close published port");
        assert!(!lock_poisoned(&host.stores.metas).contains_key(&published_port.0));

        // 2. Duplex `{fd, 0, 1}` port with `eof: false`: closing input while
        //    output is blocked/flushing transitions the port to `closing`, and
        //    `port_name_and_os_pid` must keep reporting `"0/1"` until output
        //    finishes draining and retires the generation.
        let (in_read_fd, in_write_fd) = pipe_cloexec().expect("in pipe");
        let (out_read_fd, out_write_fd) = pipe_cloexec().expect("out pipe");
        let opts = CorePortOpenOpts {
            read: true,
            write: true,
            eof: false,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(std::fs::File::from(in_read_fd)),
                Some(std::fs::File::from(out_write_fd)),
                0,
                owner_pid,
                CoreActorPortConfig {
                    high_watermark: 1 << 20,
                    low_watermark: 1 << 19,
                    ..CoreActorPortConfig::default()
                },
                &opts,
            )
            .expect("open duplex fd port");
        assert!(host.set_port_data(port, DetachedTerm::immediate(RawWord::small(7))));

        let chunk1 = vec![b'E'; 256 * 1024];
        let chunk2 = b"EOF-FLUSH-TAIL".to_vec();
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk1), 0, &mut Vec::new())
                .expect("chunk1"),
            PortCmdResult::SyncOk
        ));
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk2), 0, &mut Vec::new())
                .expect("chunk2"),
            PortCmdResult::QueuedAsync { .. }
        ));

        // Trigger input EOF while output is still flushing.
        drop(in_write_fd);

        // Wait until the reader observes EOF and transitions the port from
        // `alive` (`lookup_probe().is_alive() == true`) into `closing`
        // (`lookup_probe().is_alive() == false`, `port_info().is_some()`).
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while host.table.lookup_probe(port).is_alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !host.table.lookup_probe(port).is_alive(),
            "input EOF must start port close"
        );
        assert!(
            host.table.port_info(port).is_some(),
            "flushing duplex port must stay visible in port_info after input EOF"
        );
        assert_eq!(
            host.port_name_and_os_pid(port),
            Some((b"0/1".to_vec(), None)),
            "port_info(Port, name) must keep reporting \"0/1\" while flushing after input EOF"
        );

        // Drain the output pipe completely and verify metadata retires with the generation.
        let mut out_reader = std::fs::File::from(out_read_fd);
        let expected_len = chunk1.len() + chunk2.len();
        let mut received = Vec::with_capacity(expected_len);
        let mut buf = [0u8; 8192];
        while received.len() < expected_len {
            let n = out_reader.read(&mut buf).expect("read duplex output");
            assert!(n > 0, "output pipe closed before draining");
            received.extend_from_slice(&buf[..n]);
        }
        assert_eq!(&received[..chunk1.len()], chunk1.as_slice());
        assert_eq!(&received[chunk1.len()..], chunk2.as_slice());

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while (host.table.port_info(port).is_some()
            || lock_poisoned(&host.stores.metas).contains_key(&port.0))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(host.table.port_info(port).is_none());
        assert!(!lock_poisoned(&host.stores.metas).contains_key(&port.0));
        assert!(!lock_poisoned(&host.stores.data).contains_key(&port.0));
    }

    #[cfg(unix)]
    #[test]
    fn duplex_fd_port_close_cancels_input_immediately_retains_meta_and_defers_closed_ack() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            8,
            1 << 20,
        );
        let (_, owner_pid, owner_slot_idx) = dir.reserve_pid_on(0);
        let (in_read_fd, in_write_fd) = pipe_cloexec().expect("in pipe");
        let (out_read_fd, out_write_fd) = pipe_cloexec().expect("out pipe");
        let opts = CorePortOpenOpts {
            read: true,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                Some(std::fs::File::from(in_read_fd)),
                Some(std::fs::File::from(out_write_fd)),
                0,
                owner_pid,
                CoreActorPortConfig {
                    high_watermark: 1 << 20,
                    low_watermark: 1 << 19,
                    ..CoreActorPortConfig::default()
                },
                &opts,
            )
            .expect("open duplex fd port");
        assert!(host.set_port_data(port, DetachedTerm::immediate(RawWord::small(7))));

        let chunk1 = vec![b'D'; 256 * 1024];
        let chunk2 = b"DUPLEX-TAIL".to_vec();
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk1), 0, &mut Vec::new())
                .expect("chunk1"),
            PortCmdResult::SyncOk
        ));
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk2), 0, &mut Vec::new())
                .expect("chunk2"),
            PortCmdResult::QueuedAsync { .. }
        ));

        let owner_slot = dir.shards[0].slot_arc(owner_slot_idx).expect("owner slot");
        let mut initial = Vec::new_in(OriginAlloc::new());
        owner_slot.drain_into(&mut initial);

        // Initiate message-close while output is blocked and input is idle.
        host.port_close_msg(port, owner_pid, &mut Vec::new())
            .expect("port_close_msg");

        // 1. Input reader must exit immediately without waiting for output drain.
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 500_000_000,
        };
        let mut fds = [rustix::event::PollFd::new(
            &in_write_fd,
            rustix::event::PollFlags::empty(),
        )];
        let ready = rustix::event::poll(&mut fds, Some(&timeout)).expect("poll in_write_fd");
        assert!(
            ready > 0 && fds[0].revents().contains(rustix::event::PollFlags::ERR),
            "duplex input reader must cancel immediately on close (ready={ready}, revents={:?})",
            fds[0].revents()
        );

        // 2. Port metadata must stay live while output continues flushing.
        assert!(host.table.port_info(port).is_some());
        assert_eq!(
            host.port_name_and_os_pid(port),
            Some((b"0/1".to_vec(), None))
        );

        // 3. `{Port, closed}` must NOT arrive before queued output finishes draining.
        let mut while_flushing = Vec::new_in(OriginAlloc::new());
        owner_slot.drain_into(&mut while_flushing);
        let saw_closed_early = while_flushing
            .iter()
            .any(|sig| is_port_closed_msg(sig, port, host.atoms.closed));
        assert!(
            !saw_closed_early,
            "{{Port, closed}} must wait until output drains, got {while_flushing:?}"
        );

        // 4. Drain output pipe and verify every byte arrives, metadata retires, and `{Port, closed}` arrives.
        let mut out_reader = std::fs::File::from(out_read_fd);
        let expected_len = chunk1.len() + chunk2.len();
        let mut received = Vec::with_capacity(expected_len);
        let mut buf = [0u8; 8192];
        while received.len() < expected_len {
            let n = out_reader.read(&mut buf).expect("read duplex output");
            assert!(n > 0, "output pipe closed before draining");
            received.extend_from_slice(&buf[..n]);
        }
        assert_eq!(&received[..chunk1.len()], chunk1.as_slice());
        assert_eq!(&received[chunk1.len()..], chunk2.as_slice());

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while (host.table.port_info(port).is_some()
            || lock_poisoned(&host.stores.metas).contains_key(&port.0))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(host.table.port_info(port).is_none());
        assert!(!lock_poisoned(&host.stores.metas).contains_key(&port.0));
        assert!(!lock_poisoned(&host.stores.data).contains_key(&port.0));

        await_port_closed_msg(&owner_slot, port, host.atoms.closed);
    }

    #[cfg(unix)]
    #[test]
    fn inherited_nonblocking_pipe_writer_drains_multi_chunk_payload_across_wouldblock() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            8,
            1 << 20,
        );
        let (_, owner_pid, owner_slot_idx) = dir.reserve_pid_on(0);
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let write_file = std::fs::File::from(write_fd);
        // Simulate an already-O_NONBLOCK descriptor inherited from the host.
        set_nonblocking_fd(&write_file).expect("set O_NONBLOCK");

        let opts = CorePortOpenOpts {
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let port = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(write_file),
                0,
                owner_pid,
                CoreActorPortConfig {
                    high_watermark: 1 << 20,
                    low_watermark: 1 << 19,
                    ..CoreActorPortConfig::default()
                },
                &opts,
            )
            .expect("open nonblocking fd writer port");

        let chunk1 = vec![b'N'; 256 * 1024];
        let chunk2 = vec![b'B'; 96 * 1024];
        let chunk3 = b"NONBLOCK-FINAL-SUFFIX".to_vec();
        let expected_len = chunk1.len() + chunk2.len() + chunk3.len();

        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk1), 0, &mut Vec::new())
                .expect("chunk1"),
            PortCmdResult::SyncOk
        ));
        // Give the background writer thread time to fill the pipe and hit WouldBlock.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            host.table.port_info(port).is_some(),
            "WouldBlock on inherited O_NONBLOCK pipe must not close the port"
        );
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk2), 0, &mut Vec::new())
                .expect("chunk2"),
            PortCmdResult::QueuedAsync { .. }
        ));
        assert!(matches!(
            host.port_command(port, owner_pid, Some(&chunk3), 0, &mut Vec::new())
                .expect("chunk3"),
            PortCmdResult::QueuedAsync { .. }
        ));

        host.port_close_msg(port, owner_pid, &mut Vec::new())
            .expect("port_close_msg");

        // Drain the pipe and confirm every byte of all three chunks arrives intact.
        let mut reader = std::fs::File::from(read_fd);
        let mut received = Vec::with_capacity(expected_len);
        let mut buf = [0u8; 8192];
        while received.len() < expected_len {
            let n = reader.read(&mut buf).expect("read from nonblocking pipe");
            assert!(
                n > 0,
                "pipe closed early after {}/{} bytes",
                received.len(),
                expected_len
            );
            received.extend_from_slice(&buf[..n]);
        }
        assert_eq!(&received[..chunk1.len()], chunk1.as_slice());
        assert_eq!(
            &received[chunk1.len()..chunk1.len() + chunk2.len()],
            chunk2.as_slice()
        );
        assert_eq!(&received[chunk1.len() + chunk2.len()..], chunk3.as_slice());

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while host.table.port_info(port).is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(host.table.port_info(port).is_none());

        let owner_slot = dir.shards[0].slot_arc(owner_slot_idx).expect("owner slot");
        await_port_closed_msg(&owner_slot, port, host.atoms.closed);
    }

    #[cfg(unix)]
    #[test]
    fn port_command_uses_slot_packet_table_and_tracks_ram_file_count() {
        let (host, owner_pid, _dir) = test_host(8);
        assert_eq!(host.ram_file_count.load(Ordering::Acquire), 0);

        // 1. Open a `{packet, 2}` pipe writer port and verify `port_command` frames
        //    output using the lock-free `slot_packets` table without touching `metas`.
        let (read_fd, write_fd) = pipe_cloexec().expect("pipe");
        let opts = CorePortOpenOpts {
            framing: CorePortFraming::Packet(2),
            read: false,
            write: true,
            ..CorePortOpenOpts::default()
        };
        let fd_port = host
            .open_fd_port_with_files(
                "0/1".into(),
                None,
                Some(std::fs::File::from(write_fd)),
                0,
                owner_pid,
                CoreActorPortConfig::default(),
                &opts,
            )
            .expect("open packet 2 fd port");
        assert_eq!(host.slot_packets.get_in_slab(fd_port), Some(2));
        assert_eq!(host.ram_file_count.load(Ordering::Acquire), 0);

        assert!(matches!(
            host.port_command(fd_port, owner_pid, Some(b"hello"), 0, &mut Vec::new())
                .expect("port_command packet 2"),
            PortCmdResult::SyncOk
        ));
        host.port_close(fd_port, owner_pid, &mut Vec::new())
            .expect("close fd_port");

        let mut reader = std::fs::File::from(read_fd);
        let mut framed = Vec::new();
        reader.read_to_end(&mut framed).expect("read framed");
        assert_eq!(framed, b"\x00\x05hello");

        // 2. Open a `ram_file` port: `ram_file_count` increments to 1, `port_command`
        //    routes commands and returns `SyncOk`, and closing drops `ram_file_count` to 0.
        let ram_port = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                CorePortOpenOpts {
                    binary_mode: true,
                    ..CorePortOpenOpts::default()
                },
            )
            .expect("open ram_file_drv");
        assert_eq!(host.ram_file_count.load(Ordering::Acquire), 1);
        assert!(matches!(
            host.port_command(ram_port, owner_pid, Some(&[2]), 0, &mut Vec::new())
                .expect("ram_file command"),
            PortCmdResult::SyncOk
        ));
        host.port_close(ram_port, owner_pid, &mut Vec::new())
            .expect("close ram_port");
        assert_eq!(host.ram_file_count.load(Ordering::Acquire), 0);
    }

    #[cfg(unix)]
    #[test]
    fn open_port_env_accepts_raw_bytes_and_rejects_empty_equals_and_nul() {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::region::RegionOwner;

        let parse_env_pair = |key_bytes: &[u8], val_bytes: Option<&[u8]>| {
            let mut owner = RegionOwner::with_capacity(2048, 64);
            let mut result = None;
            owner
                .with_bif_ctx(|ctx| {
                    let k_list = ctx.heap.alloc_byte_list(key_bytes);
                    let v_w = match val_bytes {
                        Some(v) => ctx.heap.alloc_byte_list(v),
                        None => RawWord::atom(ATOM_FALSE),
                    };
                    let pair = ctx.heap.alloc_tuple(&[k_list, v_w]);
                    let env_list = ctx.heap.alloc_cons(pair, RawWord::NIL);
                    result = Some(read_raw_env_list(
                        &ctx.heap,
                        env_list,
                        NativeNameEncoding::Latin1,
                    ));
                })
                .unwrap();
            result.unwrap()
        };

        // Empty key, `=` in key, embedded NUL in key, and embedded NUL in value are rejected.
        assert!(parse_env_pair(b"", Some(b"v")).is_none());
        assert!(parse_env_pair(b"A=B", Some(b"v")).is_none());
        assert!(parse_env_pair(b"A\0B", Some(b"v")).is_none());
        assert!(parse_env_pair(b"KEY", Some(b"v\0x")).is_none());

        // Non-UTF-8 raw OS bytes in Latin1 mode are preserved losslessly.
        let parsed = parse_env_pair(b"RAW_KEY", Some(&[0x80, 0xFF, b'x']))
            .expect("raw non-utf8 env bytes should parse under Latin1");
        assert_eq!(
            parsed,
            vec![(b"RAW_KEY".to_vec(), Some(vec![0x80, 0xFF, b'x']))]
        );

        // Both `false` (`None`) and `""` (`Some(b"")`) unset the variable (`None`),
        // and binaries in `{env, ...}` are rejected per OTP `erts_osenv`.
        assert_eq!(
            parse_env_pair(b"UNSET_FALSE", None),
            Some(vec![(b"UNSET_FALSE".to_vec(), None)])
        );
        assert_eq!(
            parse_env_pair(b"UNSET_NIL", Some(b"")),
            Some(vec![(b"UNSET_NIL".to_vec(), None)])
        );
        let mut bin_owner = RegionOwner::with_capacity(512, 16);
        bin_owner
            .with_bif_ctx(|ctx| {
                let k_list = ctx.heap.alloc_byte_list(b"ZZ");
                let v_bin = dreamvm_core_heap::binary::alloc_binary_raw(&mut ctx.heap, b"val");
                let pair = ctx.heap.alloc_tuple(&[k_list, v_bin]);
                let env_list = ctx.heap.alloc_cons(pair, RawWord::NIL);
                assert!(
                    read_raw_env_list(&ctx.heap, env_list, NativeNameEncoding::Utf8).is_none(),
                    "binaries in port env tuples must be rejected with badarg"
                );
            })
            .unwrap();

        // Direct `open_port` with programmatic invalid `env` entries also fails cleanly
        // with `BadArg` instead of panicking inside `Command::env`.
        let (host, owner_pid, _dir) = test_host(8);
        for bad_env in [
            vec![(b"".to_vec(), Some(b"v".to_vec()))],
            vec![(b"A=B".to_vec(), Some(b"v".to_vec()))],
            vec![(b"A\0B".to_vec(), Some(b"v".to_vec()))],
            vec![(b"KEY".to_vec(), Some(b"v\0".to_vec()))],
        ] {
            let err = host
                .open_port(
                    0,
                    owner_pid,
                    CorePortOpenName::Spawn("/bin/true".into()),
                    CorePortOpenOpts {
                        env: bad_env,
                        ..CorePortOpenOpts::default()
                    },
                )
                .unwrap_err();
            assert!(matches!(err, CorePortErr::BadArg));
        }
    }

    #[cfg(unix)]
    #[test]
    fn spawned_port_exit_status_and_shared_reaper_reap_closed_child() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let code = Arc::new(dreamvm_core_code::CodeServer::new());
        let host = CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            Arc::new(move || Arc::clone(&code)),
            8,
            1 << 20,
        );
        let (_, owner_pid, owner_slot_idx) = dir.reserve_pid_on(0);
        let owner_slot = dir.shards[0].slot_arc(owner_slot_idx).expect("owner slot");

        // 1. Short-lived spawned port delivers `{exit_status, 7}` promptly via `pidfd_open`.
        let port = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::Spawn("/bin/sh -c 'exit 7'".into()),
                CorePortOpenOpts {
                    exit_status: true,
                    ..CorePortOpenOpts::default()
                },
            )
            .expect("spawn exit 7");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut saw_exit_7 = false;
        while !saw_exit_7 && std::time::Instant::now() < deadline {
            let mut batch = Vec::new_in(OriginAlloc::new());
            owner_slot.drain_into(&mut batch);
            for sig in &batch {
                let SignalEnvelope::Message { from, payload } = sig else {
                    continue;
                };
                if *from != port {
                    continue;
                }
                let words: &[RawWord] = match payload {
                    DetachedTerm::InlineWords { len, words, .. } => &words[..usize::from(*len)],
                    DetachedTerm::Slab(slab) => &slab.words,
                    DetachedTerm::Immediate(_) => continue,
                };
                // Outer `{Port, {exit_status, 7}}` contains both atoms/smalls in the slab.
                if words.contains(&RawWord::atom(host.atoms.exit_status))
                    && words.contains(&RawWord::small(7))
                {
                    saw_exit_7 = true;
                }
            }
            if !saw_exit_7 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(saw_exit_7, "expected {{Port, {{exit_status, 7}}}} promptly");

        // 2. Closing a port whose child stays alive briefly returns immediately and
        //    the single shared background reaper reaps the child cleanly.
        let sleeper = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::Spawn("exec sleep 0.15".into()),
                CorePortOpenOpts::default(),
            )
            .expect("spawn sleep");
        #[cfg(target_os = "linux")]
        let os_pid = host
            .port_name_and_os_pid(sleeper)
            .and_then(|(_, p)| p)
            .expect("child os_pid");
        let t0 = std::time::Instant::now();
        host.port_close(sleeper, owner_pid, &mut Vec::new())
            .expect("close sleeper");
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(100),
            "port_close must not block waiting for child exit"
        );
        #[cfg(target_os = "linux")]
        {
            let proc_stat = format!("/proc/{os_pid}/stat");
            let reap_dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::path::Path::new(&proc_stat).exists() && std::time::Instant::now() < reap_dl {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(
                !std::path::Path::new(&proc_stat).exists(),
                "shared reaper must reap closed child pid {os_pid} without leaving a zombie"
            );
        }
    }

    /// `{busy_limits_port, disabled}` is the all-ones limit on both sides
    /// (`low = high = ERL_DRV_BUSY_MSGQ_DISABLED`), not a finite threshold, and
    /// that limit is not accepted as an explicit pair.
    #[test]
    fn disabled_port_busy_limits_are_the_all_ones_limit_on_both_sides() {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::region::RegionOwner;

        let atoms = AtomTable::with_bootstrap();
        let port_atoms = CorePortAtoms::new(&atoms);
        let mut owner = RegionOwner::with_capacity(512, 16);
        owner
            .with_bif_ctx(|ctx| {
                let name = ctx.heap.alloc_tuple(&[
                    RawWord::atom(port_atoms.fd),
                    RawWord::small(0),
                    RawWord::small(1),
                ]);
                let pair = ctx
                    .heap
                    .alloc_tuple(&[RawWord::small(8), RawWord::small(32)]);
                let mut parse = |limits: RawWord| {
                    let opt = ctx
                        .heap
                        .alloc_tuple(&[RawWord::atom(port_atoms.busy_limits_port), limits]);
                    let opts = ctx.heap.alloc_cons(opt, RawWord::NIL);
                    parse_core_open_port_args(&ctx.heap, name, opts, &atoms, &port_atoms)
                };
                let (_, opts) = parse(RawWord::atom(port_atoms.disabled)).expect("disabled");
                assert_eq!(
                    (opts.high_watermark, opts.low_watermark),
                    (usize::MAX, usize::MAX)
                );
                let (_, opts) = parse(pair).expect("a finite pair");
                assert_eq!((opts.high_watermark, opts.low_watermark), (32, 8));
            })
            .unwrap();
    }

    /// Port metadata is read, pruned and retired through the same recovering
    /// lock, so a panic that poisoned it does not strand the metadata of a port
    /// that closed.
    #[test]
    fn port_metadata_is_pruned_through_a_poisoned_lock() {
        let (host, owner_pid, _dir) = test_host(4);
        let port = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                CorePortOpenOpts::default(),
            )
            .expect("open ram_file port");
        let stores = Arc::clone(&host.stores);
        let poisoner = std::thread::spawn(move || {
            let _guard = stores.metas.lock().expect("lock before the panic");
            panic!("poison the port metadata lock");
        });
        assert!(poisoner.join().is_err());
        assert!(host.stores.metas.is_poisoned());

        let label = lock_poisoned(&host.stores.metas)
            .get(&port.0)
            .map(|meta| meta.name_label.clone())
            .expect("metadata of the open port");
        assert_eq!(host.port_name_and_os_pid(port), Some((label, None)));

        let normal = DetachedTerm::immediate(RawWord::atom(host.atoms.normal));
        assert_eq!(host.on_linked_process_exit(owner_pid, &normal), 1);
        assert!(
            !lock_poisoned(&host.stores.metas).contains_key(&port.0),
            "the closed port's metadata is pruned despite the poison"
        );
    }

    /// The data cells of closed ports are dropped once the table is more than
    /// twice the number of live ports, judged from the live count alone.
    #[test]
    fn port_data_cells_of_closed_ports_are_swept_once_they_outnumber_live_ports() {
        let (host, owner_pid, _dir) = test_host(80);
        let open = || {
            host.open_port(
                0,
                owner_pid,
                CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
                CorePortOpenOpts::default(),
            )
            .expect("open ram_file port")
        };
        let data = || DetachedTerm::immediate(RawWord::small(7));
        let ports: Vec<RawWord> = (0..66).map(|_| open()).collect();
        for &port in &ports {
            assert!(host.set_port_data(port, data()));
        }
        assert_eq!(lock_poisoned(&host.stores.data).len(), 66);

        let (survivor, closed) = ports.split_last().expect("ports");
        // Closed in the table alone, as a driver's own exit does, so only the sweep can
        // drop their cells.
        for &port in closed {
            let _ = host
                .table
                .close_port(port, host.atoms.normal, host.trap_host.as_ref());
        }
        assert!(host.set_port_data(*survivor, data()));
        assert_eq!(
            lock_poisoned(&host.stores.data)
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            vec![survivor.0]
        );
    }

    /// A driver that does nothing: a port the host opened no metadata for.
    struct NullDriver;
    impl PortDriver for NullDriver {
        fn driver_name(&self) -> &'static str {
            "null_stub"
        }
        fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
            SyncWriteOutcome::Completed
        }
        fn control(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
            Err(dreamvm_core_word::ATOM_BADARG)
        }
        fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
            Err(dreamvm_core_word::ATOM_BADARG)
        }
        fn close(&self) {}
    }

    fn open_ram_file(host: &CorePortHost, owner_pid: RawWord) -> RawWord {
        host.open_port(
            0,
            owner_pid,
            CorePortOpenName::RamFile(b"ram_file_drv".to_vec()),
            CorePortOpenOpts::default(),
        )
        .expect("open ram_file port")
    }

    #[test]
    fn closing_a_port_retires_its_data_cell_and_ram_file_index_entry() {
        let (host, owner_pid, _dir) = test_host(8);
        let port = open_ram_file(&host, owner_pid);
        let other = open_ram_file(&host, owner_pid);
        for p in [port, other] {
            assert!(host.set_port_data(p, DetachedTerm::immediate(RawWord::small(7))));
        }
        assert!(lock_poisoned(&host.stores.ram_files).contains_key(&port.0));

        host.close_port(port, host.atoms.normal).expect("close");

        assert!(!lock_poisoned(&host.stores.data).contains_key(&port.0));
        assert!(!lock_poisoned(&host.stores.ram_files).contains_key(&port.0));
        // The other port's cell and index entry stay.
        assert!(lock_poisoned(&host.stores.data).contains_key(&other.0));
        assert!(lock_poisoned(&host.stores.ram_files).contains_key(&other.0));
    }

    #[test]
    fn port_data_is_not_stored_for_a_closed_port() {
        let (host, owner_pid, _dir) = test_host(8);
        let port = open_ram_file(&host, owner_pid);
        host.close_port(port, host.atoms.normal).expect("close");

        assert!(!host.set_port_data(port, DetachedTerm::immediate(RawWord::small(7))));
        assert!(lock_poisoned(&host.stores.data).is_empty());
        assert!(
            host.with_port_data(port, |_| ()).is_none(),
            "a closed port reads nothing"
        );
    }

    /// A port flushing its close is no longer a valid lookup for its data cell, yet
    /// its driver can still hold external I/O, so readiness still counts it.
    #[test]
    fn a_flushing_port_has_no_data_but_still_counts_as_external() {
        let (host, owner_pid, _dir) = test_host(8);
        let port = host
            .table
            .open_port(
                0,
                owner_pid,
                PortDriverKind::Custom(Box::new(FlushingStubDriver)),
                CoreActorPortConfig::default(),
                host.trap_host.as_ref(),
            )
            .expect("open stub");
        assert!(host.set_port_data(port, DetachedTerm::immediate(RawWord::small(7))));
        assert_eq!(host.active_external_port_count(), 1);

        host.port_close(port, owner_pid, &mut Vec::new())
            .expect("initiate flushing close");
        assert!(host.table.port_info(port).is_some());
        assert!(!host.table.lookup_probe(port).is_alive());

        assert!(!host.set_port_data(port, DetachedTerm::immediate(RawWord::small(8))));
        assert!(host.with_port_data(port, |_| ()).is_none());
        assert_eq!(host.active_external_port_count(), 1);

        host.table.finish_close(port, host.trap_host.as_ref());
        host.retire_meta(port);
        assert_eq!(host.active_external_port_count(), 0);
        assert!(!lock_poisoned(&host.stores.data).contains_key(&port.0));
    }

    /// A reader racing the close sees the stored term or no live port, never the
    /// `undefined` of a cell the retirement just removed.
    #[test]
    fn a_data_reader_racing_the_close_never_sees_an_empty_cell() {
        let (host, owner_pid, _dir) = test_host(8);
        let host = Arc::new(host);
        for _ in 0..200 {
            let port = open_ram_file(&host, owner_pid);
            assert!(host.set_port_data(port, DetachedTerm::immediate(RawWord::small(7))));
            let closer = {
                let host = Arc::clone(&host);
                std::thread::spawn(move || {
                    host.close_port(port, host.atoms.normal).expect("close");
                })
            };
            while let Some(cell_present) = host.with_port_data(port, |cell| cell.is_some()) {
                assert!(cell_present, "a set cell reads back until the port is gone");
            }
            closer.join().expect("closer");
        }
    }

    /// Retiring a port also drops a RAM-file index entry inserted after it closed.
    #[test]
    fn retiring_a_closed_port_drops_a_late_ram_file_entry() {
        let (host, owner_pid, _dir) = test_host(8);
        let port = open_ram_file(&host, owner_pid);
        host.close_port(port, host.atoms.normal).expect("close");
        let state = Arc::new(Mutex::new(RamFilePort::new(false)));
        lock_poisoned(&host.stores.ram_files).insert(port.0, Arc::downgrade(&state));

        host.stores.retire(&host.table, port);

        assert!(!lock_poisoned(&host.stores.ram_files).contains_key(&port.0));
    }

    #[test]
    fn port_data_reader_runs_without_the_cell_lock() {
        let (host, owner_pid, _dir) = test_host(8);
        let port = open_ram_file(&host, owner_pid);
        let other = open_ram_file(&host, owner_pid);
        assert!(host.set_port_data(port, DetachedTerm::immediate(RawWord::small(7))));

        let seen = host.with_port_data(port, |cell| {
            // Checked first: a regression that holds the lock would hang the setter.
            assert!(host.stores.data.try_lock().is_ok(), "the cell lock is free");
            // The reader may use the host, which takes the same lock.
            assert!(host.set_port_data(other, DetachedTerm::immediate(RawWord::small(8))));
            cell.map(|term| matches!(term, DetachedTerm::Immediate(w) if *w == RawWord::small(7)))
        });
        assert_eq!(seen, Some(Some(true)));
    }

    #[test]
    fn external_port_count_includes_ports_the_host_holds_no_metadata_for() {
        let (host, owner_pid, _dir) = test_host(8);
        assert_eq!(host.active_external_port_count(), 0);
        // Opened through the table alone, as an accepted inet connection is.
        let port = host
            .table
            .open_port(
                0,
                owner_pid,
                PortDriverKind::Custom(Box::new(NullDriver)),
                CoreActorPortConfig::default(),
                host.trap_host.as_ref(),
            )
            .expect("open stub");
        assert!(!lock_poisoned(&host.stores.metas).contains_key(&port.0));
        assert_eq!(host.active_external_port_count(), 1);

        let metered = open_ram_file(&host, owner_pid);
        assert_eq!(host.active_external_port_count(), 2);
        host.close_port(metered, host.atoms.normal).expect("close");
        assert_eq!(host.active_external_port_count(), 1);
    }

    #[test]
    fn an_incomplete_packet_is_released_at_end_of_input_and_a_partial_line_is_kept() {
        let mut packets = CorePortFramer::with_max_packet_bytes(CorePortFraming::Packet(4), 4096);
        let (items, status) = packets.push_bytes(&[0, 0, 0, 10, b'a', b'b']);
        assert!(items.is_empty() && status.is_ok());
        assert_eq!(packets.pending.len(), 6);
        packets.drop_incomplete_packet();
        assert_eq!(packets.pending.capacity(), 0);
        assert!(packets.flush_eof().is_empty());

        let mut lines = CorePortFramer::with_max_packet_bytes(CorePortFraming::Line(64), 4096);
        let (items, status) = lines.push_bytes(b"tail");
        assert!(items.is_empty() && status.is_ok());
        lines.drop_incomplete_packet();
        assert_eq!(
            lines.flush_eof(),
            vec![FramedInboundItem::Line {
                eol: false,
                bytes: b"tail".to_vec()
            }]
        );
    }
}
