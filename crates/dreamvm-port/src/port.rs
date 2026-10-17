//! Per-port state: child process, I/O handles, and owner tracking.
//!
//! ## Port lifecycle
//!
//! A port is opened by `open_port/2` and closed by:
//! - An explicit `port_close/1` from Erlang code.
//! - The OS child process exiting (the stdout reader task detects EOF).
//! - The owner process exiting (the scheduler calls
//!   `PortTable::close_ports_for_owner`).
//!
//! When a port closes it delivers `{Port, closed}` to the owner mailbox
//! (OTP `deliver_read_message` EOF path).
//!
//! ## Stdin writes
//!
//! `port_command/2` writes Data (binary or iolist flattened to bytes) to the
//! child's stdin pipe. The write is driven via `trap_io`: when called from a
//! scheduler slot (`async_bif::current_pid()` is set), the write is scheduled
//! as a tokio task and the caller process is parked until it completes. When
//! called off-slot (unit tests), `trap_io` falls back to a synchronous
//! `block_on`.
//!
//! OTP: `erts_port_command` drives the write asynchronously via the port-driver
//! I/O infrastructure; the BEAM process is suspended until the command is
//! accepted.
//!
//! ## Stdout reading
//!
//! A dedicated tokio task transfers each completed read through the existing
//! message channel. The selected PortTable FIFO retains the original bytes
//! while its Home prepares framing and delivers each output. Completed source
//! retirement permits the reader to rearm.
//!
//! ## OTP message shapes
//!
//! - `{Port, {data, Bytes}}`: stdout data arrived.
//! - `{Port, eof}`: stdout reached EOF (child closed its write end), only with
//!   the `eof` (soft-eof) open_port option.
//! - `{Port, {exit_status, N}}`: child exited with status `N` (only with the
//!   `exit_status` option).
//! - `{Port, closed}`: port was closed (by `port_close/1` or owner exit).

use std::process::Stdio;
use std::sync::Arc;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[cfg(unix)]
use command_fds::{CommandFdExt, FdMapping};

use dreamvm_resources::env_store::EnvStore;
use dreamvm_resources::io_accounting::IoAccounting;

use dreamvm_term::OwnedTerm;

#[cfg(unix)]
use std::os::fd::AsFd;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, oneshot};

use dreamvm_term::{Pid as DreamPid, Port as DreamPort};

// ---------------------------------------------------------------------------
// PacketMode
// ---------------------------------------------------------------------------

/// Packet framing mode for a port's stdout stream.
///
/// OTP: `{packet, N}` open_port option.
///
/// The framer is applied at read time in the stdout-reader tokio task:
/// - `Raw`: no framing, data is forwarded as it arrives.
/// - `N1` / `N2` / `N4`: big-endian length prefix of 1/2/4 bytes followed by
///   exactly that many data bytes. Each framed unit is delivered as a single
///   [`PortMessage::Data`].
/// - `Line(max)`: line-buffered delivery (`{line, max}` or the bare `line`
///   option which uses 512). Each delivered unit is a [`PortMessage::LineData`]
///   carrying the line bytes and an `eol` flag. A complete line (ended by `\n`,
///   newline stripped) delivers `eol = true`; a line longer than `max` is split
///   into `eol = false` chunks of `max` bytes each, with the final
///   newline-terminated remainder delivered `eol = true`. A trailing partial
///   line at EOF (no `\n`) delivers `eol = false`.
///
///   OTP: `read_linebuf` (`LINEBUF_EOL` / `LINEBUF_NOEOL`);
///   `deliver_read_message` wraps line data as `{eol | noeol, Line}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PacketMode {
    /// No framing. Pass data through as it arrives (default).
    #[default]
    Raw,
    /// 1-byte big-endian length prefix.
    N1,
    /// 2-byte big-endian length prefix.
    N2,
    /// 4-byte big-endian length prefix.
    N4,
    /// Line mode with a maximum line length (the `{line, L}` open_port option;
    /// the bare `line` atom uses 512).
    ///
    /// Each delivered unit is a [`PortMessage::LineData`] carrying the line
    /// bytes and an `eol` flag, matching OTP's `{eol | noeol, Line}` line-buffer
    /// framing (`read_linebuf`).
    Line(usize),
}

// ---------------------------------------------------------------------------
// BusyLimits -- port output-queue busy watermarks
// ---------------------------------------------------------------------------

/// The high / low busy watermarks for a port's output queue (the
/// `{busy_limits_port, disabled | {Low, High}}` open_port option).
///
/// When the port's queued-but-not-yet-written output crosses `high` the port
/// is marked *busy* and further `port_command/2` senders suspend; when the
/// queue drains back to `low` or below the port un-busies and suspended
/// senders resume. This hysteresis band is OTP's `set_busy_port`, driven by
/// the driver output-queue size against the `high_watermark` /
/// `low_watermark` configured in `erts_open_driver` (default `high = 8192`,
/// `low = high / 2 = 4096`).
///
/// `disabled` is represented by [`Self::DISABLED`] (both watermarks at the
/// `~0` sentinel, `ERL_DRV_BUSY_MSGQ_DISABLED`): a port whose output queue
/// can never reach `u64::MAX` is thus never busy, so back-pressure is a
/// no-op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusyLimits {
    /// The low watermark: the port un-busies when the queue drains to `<= low`.
    pub low: u64,
    /// The high watermark: the port becomes busy when the queue exceeds `high`.
    pub high: u64,
}

impl BusyLimits {
    /// OTP's default port output-queue high watermark.
    pub const DEFAULT_HIGH: u64 = 8192;
    /// OTP's default port output-queue low watermark (`high / 2`).
    pub const DEFAULT_LOW: u64 = Self::DEFAULT_HIGH / 2;
    /// The `ERL_DRV_BUSY_MSGQ_DISABLED` sentinel (`~0`).
    pub const DISABLED_SENTINEL: u64 = u64::MAX;

    /// `{busy_limits_port, disabled}`: a queue that can never reach `u64::MAX`
    /// never goes busy.
    pub const DISABLED: Self = Self {
        low: Self::DISABLED_SENTINEL,
        high: Self::DISABLED_SENTINEL,
    };

    /// The OTP default watermark band applied to every port that does not set
    /// `busy_limits_port` (`high = 8192`, `low = 4096`).
    pub const fn default_band() -> Self {
        Self {
            low: Self::DEFAULT_LOW,
            high: Self::DEFAULT_HIGH,
        }
    }

    /// `true` when back-pressure is disabled (the queue can never reach the
    /// high watermark).
    pub fn is_disabled(&self) -> bool {
        self.high == Self::DISABLED_SENTINEL
    }
}

impl Default for BusyLimits {
    fn default() -> Self {
        Self::default_band()
    }
}

// ---------------------------------------------------------------------------
// PortWrite -- a command's outcome plus OTP's busy-port distinction
// ---------------------------------------------------------------------------

/// What one port command produced, together with OTP's `ERTS_PORT_OP_BUSY`
/// answer for it.
///
/// OTP's `erts_port_output` has two answers for an accepted command, and the
/// caller does different things with them (`bif.c:2566-2578`):
///
/// - `ERTS_PORT_OP_DONE` / `ERTS_PORT_OP_SCHEDULED` -- the port was not busy,
///   the driver took the command, and `Port ! Msg` returns immediately.
/// - `ERTS_PORT_OP_BUSY` -- the port was already busy, so the sender is
///   suspended on the port (`erts_suspend(p, ERTS_PROC_LOCK_MAIN, pt)`) and the
///   send yields.
///
/// The host-valued [`SelectedPortWriteOutcome`] alone does not describe this
/// distinction: every write on a scheduler slot traps
/// whether or not the port was busy. The trap is the *write*, not the
/// *suspend*. Carrying the answer explicitly is what lets
/// `Port ! {Owner, {command, Data}}` discard the trap for an accepted command
/// and park the sender on a busy one.
pub struct PortWrite {
    /// Host-valued immediate completion or destination-scoped trap.
    pub outcome: SelectedPortWriteOutcome,
    /// OTP's `ERTS_PORT_OP_BUSY`: the port was already busy at the single
    /// busy-flag read that governs this command, so its sender must suspend on
    /// the port. That read is taken once, before the command's iodata is
    /// framed, and every consumer of the answer takes it from here rather than
    /// reading the flag again.
    pub suspended: bool,
}

/// Dormant selected OS-port write prepared before lexical trap publication.
///
/// The host worker is admitted but waits on a private start latch. Dropping
/// this value leaves queue accounting, busy state, stdin, and byte counters
/// untouched. After the scheduler installs the exact pending trap and commits
/// its continuation, [`Self::commit`] publishes the queue edge and releases
/// the worker without another allocation point.
#[doc(hidden)]
#[must_use = "a prepared selected port write must install or retire its trap"]
pub(crate) struct PreparedSelectedPortWrite {
    future: Option<dreamvm_error::TrapFuture>,
    start: Option<oneshot::Sender<SelectedPortWriteStart>>,
    io_accounting: Arc<IoAccounting>,
    out_queue_bytes: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    limits: BusyLimits,
    queued_len: u64,
    payload_len: usize,
    already_busy: bool,
    order: Arc<SelectedPortWriteOrder>,
    turn: PreparedSelectedPortWriteTurn,
    profile_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

impl PreparedSelectedPortWrite {
    /// Withdraw the destination-scoped trap before the write can start.
    pub(crate) fn take_trap(&mut self) -> dreamvm_error::TrapFuture {
        self.future
            .take()
            .expect("one prepared selected write owns one trap")
    }

    /// Replace the command completion with one exact lexical send value.
    pub(crate) fn take_return_trap(
        &mut self,
        return_value: SelectedPortWriteReturn,
    ) -> dreamvm_error::TrapFuture {
        let completion = self.take_trap();
        Box::pin(async move {
            let _host_completion = completion.await;
            dreamvm_error::TrapCompletion::Resume(return_value.into_resume_recipe())
        })
    }

    /// Independently retire the original dormant worker and observer sources.
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let Self {
            future,
            start,
            profile_activity,
            order,
            turn,
            io_accounting: _,
            out_queue_bytes: _,
            busy: _,
            limits: _,
            queued_len: _,
            payload_len: _,
            already_busy: _,
        } = self;
        let mut first = None;
        let mut retain = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        };
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(future),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(start),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(profile_activity),
        )));
        let PreparedSelectedPortWriteTurn {
            completed,
            successor,
        } = turn;
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(completed),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(successor),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(order),
        )));
        first.map_or(Ok(()), Err)
    }

    /// Publish queue/accounting state and release the already-admitted worker.
    pub(crate) fn commit(mut self) -> crate::table::SelectedPortRetirement {
        debug_assert!(self.future.is_none());
        self.io_accounting.record_output(self.payload_len);
        if !self.already_busy {
            let queued = self
                .out_queue_bytes
                .fetch_add(self.queued_len, Ordering::AcqRel)
                + self.queued_len;
            if !self.limits.is_disabled() && queued > self.limits.high {
                self.busy.store(true, Ordering::Release);
            }
        }
        let start = self
            .start
            .take()
            .expect("one admitted write has one original start latch");
        let activation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(activity) = &self.profile_activity {
                let _ = activity.activate();
            }
        }))
        .err();
        let turn = if self.already_busy {
            SelectedPortWriteStart::Deferred(self.turn, self.order)
        } else {
            SelectedPortWriteStart::Admitted(self.turn.commit(&self.order))
        };
        // Tokio's VALUE_SENT publication precedes receiver wake. An observer
        // incident cannot prevent this original driver attempt; a wake incident
        // cannot turn accepted publication back into a replayable command.
        let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| start.send(turn)));
        let (refused, wake) = match sent {
            Ok(Ok(())) => (None, None),
            Err(incident) => (None, Some(incident)),
            Ok(Err(source)) => {
                if !self.already_busy {
                    let remaining = self
                        .out_queue_bytes
                        .fetch_sub(self.queued_len, Ordering::AcqRel)
                        .saturating_sub(self.queued_len);
                    if !self.limits.is_disabled() && remaining <= self.limits.low {
                        self.busy.store(false, Ordering::Release);
                    }
                }
                (Some(source), None)
            }
        };
        crate::table::SelectedPortRetirement::write_sources(
            refused,
            self.profile_activity.take(),
            activation,
            wake,
        )
    }
}

/// One dormant NIF trace command to a generic OS port. The exact ETF source
/// remains here until the complete trace fanout admits; dropping this value
/// leaves the child descriptor and queue counters untouched.
#[must_use = "a prepared trace write must commit or return its source"]
pub(crate) struct PreparedSelectedTraceOsWrite {
    start: oneshot::Sender<(SelectedPortWriteTurn, Vec<u8>)>,
    framed: Vec<u8>,
    packet_header_len: usize,
    payload_len: usize,
    order: Arc<SelectedPortWriteOrder>,
    turn: PreparedSelectedPortWriteTurn,
    io_accounting: Arc<IoAccounting>,
    out_queue_bytes: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    limits: BusyLimits,
    profile_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

impl PreparedSelectedTraceOsWrite {
    pub(crate) fn complete_trace_suffix(&mut self, original_len: usize, suffix: &[u8]) -> bool {
        let payload_len = self
            .payload_len
            .checked_sub(original_len)
            .and_then(|prefix| prefix.checked_add(suffix.len()))
            .expect("an admitted trace suffix belongs to its original payload");
        let maximum = match self.packet_header_len {
            0 => usize::MAX,
            1 => u8::MAX as usize,
            2 => u16::MAX as usize,
            4 => u32::MAX as usize,
            _ => unreachable!("an admitted packet header has a supported width"),
        };
        if payload_len > maximum {
            return false;
        }
        let prefix = self.framed.len() - original_len;
        assert!(
            prefix + suffix.len() <= self.framed.capacity(),
            "trace clock capacity precedes the effect"
        );
        self.framed.truncate(prefix);
        self.framed.extend_from_slice(suffix);
        self.payload_len = payload_len;
        if self.packet_header_len != 0 {
            self.framed[..self.packet_header_len]
                .copy_from_slice(&(payload_len as u32).to_be_bytes()[4 - self.packet_header_len..]);
        }
        true
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let Self {
            start,
            framed,
            packet_header_len: _,
            payload_len: _,
            order,
            turn,
            io_accounting,
            out_queue_bytes,
            busy,
            limits: _,
            profile_activity,
        } = self;
        let PreparedSelectedPortWriteTurn {
            completed,
            successor,
        } = turn;
        let mut first = None;
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(start))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(completed))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(successor))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(profile_activity))),
        ] {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        drop((framed, order, io_accounting, out_queue_bytes, busy));
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn into_payload(mut self) -> Vec<u8> {
        if self.packet_header_len != 0 {
            let len = self.payload_len;
            self.framed.copy_within(self.packet_header_len.., 0);
            self.framed.truncate(len);
        }
        self.framed
    }

    pub(crate) fn commit_contained(self) -> crate::table::SelectedTracePortCommitOutcome {
        let Self {
            start,
            framed,
            packet_header_len: _,
            payload_len,
            order,
            turn,
            io_accounting,
            out_queue_bytes,
            busy,
            limits,
            profile_activity,
        } = self;
        let queued_len = framed.len() as u64;
        let turn = turn.commit(&order);
        io_accounting.record_output(payload_len);
        let queued = out_queue_bytes.fetch_add(queued_len, Ordering::AcqRel) + queued_len;
        if !limits.is_disabled() && queued > limits.high {
            busy.store(true, Ordering::Release);
        }
        let activation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(activity) = &profile_activity {
                let _ = activity.activate();
            }
        }))
        .err();
        // Tokio 1.52.3 oneshot::Inner::complete marks VALUE_SENT and checks
        // receiver closure before invoking its Waker. Catch only this original
        // send boundary: a wake incident follows accepted publication.
        let sent =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| start.send((turn, framed))));
        if let Ok(Err(source)) = sent {
            let remaining = out_queue_bytes
                .fetch_sub(queued_len, Ordering::AcqRel)
                .saturating_sub(queued_len);
            if !limits.is_disabled() && remaining <= limits.low {
                busy.store(false, Ordering::Release);
            }
            // The exact refused turn and bytes remain owned until the table
            // caller receives this disposition and retires them offloan.
            return crate::table::SelectedTracePortCommitOutcome {
                delivered: false,
                incidents: [activation, None],
                refused: Some(source),
                activity: profile_activity,
                uncommitted: None,
            };
        }
        crate::table::SelectedTracePortCommitOutcome {
            delivered: true,
            incidents: [activation, sent.err()],
            refused: None,
            activity: profile_activity,
            uncommitted: None,
        }
    }
}

/// A source-free ordering link shared by ordinary commands and NIF trace
/// commands to the same OS port. Only the short tail swap takes the mutex;
/// descriptor I/O happens after the predecessor has completed.
#[derive(Default)]
pub(crate) struct SelectedPortWriteOrder {
    tail: Mutex<Option<oneshot::Receiver<()>>>,
}

pub(crate) struct PreparedSelectedPortWriteTurn {
    completed: oneshot::Sender<()>,
    successor: oneshot::Receiver<()>,
}

impl PreparedSelectedPortWriteTurn {
    fn new() -> Self {
        let (completed, successor) = oneshot::channel();
        Self {
            completed,
            successor,
        }
    }

    fn commit(self, order: &SelectedPortWriteOrder) -> SelectedPortWriteTurn {
        let predecessor = order
            .tail
            .lock()
            .expect("the port write tail swap cannot poison")
            .replace(self.successor);
        SelectedPortWriteTurn {
            predecessor,
            _completed: self.completed,
        }
    }
}

pub(crate) struct SelectedPortWriteTurn {
    predecessor: Option<oneshot::Receiver<()>>,
    // Dropping this sender releases the next write even on close or failure.
    _completed: oneshot::Sender<()>,
}

pub(crate) enum SelectedPortWriteStart {
    Admitted(SelectedPortWriteTurn),
    Deferred(PreparedSelectedPortWriteTurn, Arc<SelectedPortWriteOrder>),
}

impl SelectedPortWriteStart {
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Admitted(turn) => turn.retire(),
            Self::Deferred(turn, order) => {
                let PreparedSelectedPortWriteTurn {
                    completed,
                    successor,
                } = turn;
                let mut first = None;
                let mut retain = |result: std::thread::Result<()>| {
                    if let Err(incident) = result {
                        if first.is_none() {
                            first = Some(incident);
                        } else if let Err(secondary) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(incident)
                            }))
                        {
                            std::mem::forget(secondary);
                        }
                    }
                };
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(completed),
                )));
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(successor),
                )));
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(order),
                )));
                first.map_or(Ok(()), Err)
            }
        }
    }

    fn after_busy(self) -> SelectedPortWriteTurn {
        match self {
            Self::Admitted(turn) => turn,
            Self::Deferred(turn, order) => turn.commit(&order),
        }
    }
}

impl SelectedPortWriteTurn {
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let Self {
            predecessor,
            _completed: completed,
        } = self;
        let first =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(predecessor))).err();
        let second =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(completed))).err();
        match (first, second) {
            (Some(first), Some(second)) => {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(second)))
                {
                    std::mem::forget(secondary);
                }
                Err(first)
            }
            (Some(first), None) | (None, Some(first)) => Err(first),
            (None, None) => Ok(()),
        }
    }

    async fn wait(&mut self) {
        if let Some(predecessor) = self.predecessor.take() {
            let _ = predecessor.await;
        }
    }
}

/// Selected completion authority for one port write.
///
/// Direct `port_command` calls observe the host completion. A port-targeted
/// send instead returns its lexical message or fixed atom even when a busy
/// write parks, so that exact return source moves into the trap recipe.
#[doc(hidden)]
pub enum SelectedPortWriteOutcome {
    /// `port_command` observes the child-input completion.
    Command(dreamvm_resources::native_trap::SelectedTrapAdmission<PortWriteCompletion>),
    /// A send returns one source selected before the write starts.
    Return(dreamvm_resources::native_trap::SelectedTrapAdmission<SelectedPortWriteReturn>),
}

/// Exact selected return source retained across a busy port write.
#[doc(hidden)]
#[derive(Clone)]
pub enum SelectedPortWriteReturn {
    /// Rootless fixed atom, for example `ok` from `send/3`.
    Atom(erly_symbols::Atom),
    /// Immutable lexical message returned by `send/2` or the send opcode.
    Owned(OwnedTerm),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedPortWriteError {
    /// The port identity, packet shape, or write capability is invalid.
    Badarg,
    /// Exact storage or host trap admission failed before publication.
    SystemLimit,
}

impl From<dreamvm_resources::native_trap::SelectedTrapAdmissionError> for SelectedPortWriteError {
    fn from(error: dreamvm_resources::native_trap::SelectedTrapAdmissionError) -> Self {
        match error {
            dreamvm_resources::native_trap::SelectedTrapAdmissionError::NoRuntime => Self::Badarg,
            dreamvm_resources::native_trap::SelectedTrapAdmissionError::Storage => {
                Self::SystemLimit
            }
        }
    }
}

type PortWriteFailure = SelectedPortWriteError;

impl SelectedPortWriteReturn {
    fn into_resume_recipe(self) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
        match self {
            Self::Atom(atom) => dreamvm_error::resume::return_build(move |builder| {
                let result = builder.atom(atom)?;
                builder.select_result(result)
            }),
            Self::Owned(source) => dreamvm_error::resume::return_owned(source),
        }
    }
}

/// Process-independent result of one selected child-input write.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum PortWriteCompletion {
    /// The port accepted and flushed the command.
    Success,
    /// The port closed or the command descriptor rejected the write.
    Error,
}

impl PortWriteCompletion {}

/// Descriptors used to communicate with a spawned port program.
///
/// OTP uses standard input and output by default. The `nouse_stdio` option
/// moves the command pipe to descriptor 3 and the data pipe to descriptor 4,
/// leaving the child's standard streams inherited from the VM process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpawnIo {
    /// Communicate over standard input and standard output (`use_stdio`).
    #[default]
    Stdio,
    /// Communicate over descriptors 3 and 4 (`nouse_stdio`).
    FileDescriptors3And4,
}

// ---------------------------------------------------------------------------
// PortConfig
// ---------------------------------------------------------------------------

/// Configuration for a new port, built by `open_port/2`.
///
/// OTP: `erlang:open_port(PortName, PortSettings)`.
///
/// Derives `Default` so that construction sites can use struct-update syntax
/// (`PortConfig { program, args, ..Default::default() }`) and remain stable
/// when new fields are added. The derived defaults match BEAM's documented
/// defaults: no `cd`, byte-stream mode (`binary_mode: false`), `eof: false`,
/// `exit_status: false`, `PacketMode::Raw`, no env overrides, and
/// `stderr_to_stdout: false`, and standard-descriptor child communication.
#[derive(Debug, Clone, Default)]
pub struct PortConfig {
    /// The OTP port *name*, reported by `erlang:port_info(P, name)` and shown
    /// in observer's port panel "Name" column.
    ///
    /// This is the command string the user passed to `open_port`, NOT the
    /// resolved executable:
    /// - For `{spawn, Cmd}` this is `Cmd` (e.g. `"grep foo"`), even though
    ///   `program` is `/bin/sh` and `args` is `["-c", Cmd]`.
    /// - For `{spawn_executable, Path}` this is `Path` (same as `program`).
    ///
    /// When empty (direct `PortConfig` construction that does not set it), the
    /// port name falls back to `program`. OTP: `erl_bif_info.c`
    /// `make_port_info_term` `am_name` returns the driver-supplied port name.
    pub name: String,

    /// Path to the executable.
    ///
    /// For `{spawn, Cmd}` this is `/bin/sh`; `args` will be `["-c", Cmd]`.
    /// For `{spawn_executable, Path}` this is the exact path.
    pub program: String,

    /// Argument list for the executable.
    ///
    /// For `{spawn, Cmd}` this is `["-c", Cmd]`.
    /// For `{spawn_executable, Path}` this comes from the `{args, [...]}` option.
    pub args: Vec<String>,

    /// Explicit value for the executable's `argv[0]` (`{arg0, Value}`).
    ///
    /// This option is valid only for `{spawn_executable, Path}`. `None` uses
    /// the executable path, as the operating system normally would.
    pub arg0: Option<String>,

    /// Working directory override (`{cd, Dir}`).  `None` = inherit.
    pub cd: Option<String>,

    /// Accepted scheduler hint from `{parallelism, Boolean}`.
    /// The default is false. The canonical Port seat retains this value.
    pub parallelism: bool,

    /// `true` when the `binary` option was passed (`{mode, binary}`).
    ///
    /// When `false`, stdout/stderr data is delivered as a proper byte list.
    /// When `true`, data is delivered as a binary.
    pub binary_mode: bool,

    /// `true` when the `eof` option was passed.
    ///
    /// OTP: when `eof` is set, the port is not closed at EOF and a
    /// `{Port, eof}` message is sent to the owner instead of an exit signal.
    /// When `false` (the default), EOF closes the port and sends a port-exit
    /// signal (`{'EXIT', Port, normal}` to a trapping owner) to the owner,
    /// wired through `PortMessage::Exit` and the scheduler's
    /// `deliver_port_exit_signal`.
    pub eof: bool,

    /// `true` when the `exit_status` option was passed.
    ///
    /// OTP: when `exit_status` is set, a `{Port, {exit_status, N}}` message
    /// is sent to the owner when the child process exits. When `false` (the
    /// default), no exit-status message is delivered.
    pub exit_status: bool,

    /// Packet framing mode (`{packet, N}` option). Default is `Raw`.
    pub packet: PacketMode,

    /// Environment variables to set or remove in the child process.
    ///
    /// Each entry is `(key, Some(value))` to set, or `(key, None)` to remove
    /// the variable from the inherited environment.
    ///
    /// OTP: `{env, [{Key, Val | false}]}` open_port option. The port driver
    /// spawns the child with the VM-owned environment table as the base, then
    /// merges the per-port overrides on top.
    pub env: Vec<(String, Option<String>)>,

    /// `true` when the `stderr_to_stdout` option was passed: the child's
    /// stderr is merged into the same pipe as stdout (so port owners receive
    /// stderr output as port data on the stdout channel).
    ///
    /// OTP: `stderr_to_stdout` open_port option. Used by `peer.erl` when
    /// spawning attached child nodes.
    pub stderr_to_stdout: bool,

    /// Descriptors used for communication with a spawned child.
    pub spawn_io: SpawnIo,

    /// Data direction (the `in` / `out` open_port options).
    ///
    /// OTP: `in` sets `DO_READ`, `out` sets `DO_WRITE`, and the absence of any
    /// direction option defaults to `DO_READ | DO_WRITE`. The Rust default is
    /// `ReadWrite`.
    pub direction: Direction,

    /// The port output-queue busy watermarks (`{busy_limits_port, _}` option).
    ///
    /// The default band uses OTP's `high = 8192`, `low = 4096` values.
    /// `{busy_limits_port, disabled}` disables port backpressure.
    pub busy_limits_port: BusyLimits,
}

/// The data direction of a port (`in` / `out` open_port options).
///
/// OTP encodes this as the `read_write` bitmask (`DO_READ` / `DO_WRITE`). A
/// port that does not read from the child (no `DO_READ`) delivers no
/// `{Port, {data, _}}` messages to its owner; a port that does not write to
/// the child (no `DO_WRITE`) cannot accept `port_command/2`. The default (no
/// `in`/`out` option) is bidirectional.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    /// Bidirectional: read from and write to the child (the OTP default when
    /// neither `in` nor `out` is given). Both `in` and `out` together also map
    /// here.
    #[default]
    ReadWrite,
    /// Read-only (`in` without `out`): the owner receives child output but the
    /// port does not write to the child.
    ReadOnly,
    /// Write-only (`out` without `in`): the port writes to the child but the
    /// child's stdout is not delivered to the owner as port data.
    WriteOnly,
}

impl Direction {
    /// `true` when the port reads from the child (delivers `{Port, {data, _}}`).
    pub fn reads(self) -> bool {
        matches!(self, Direction::ReadWrite | Direction::ReadOnly)
    }

    /// `true` when the port writes commands to the child.
    pub fn writes(self) -> bool {
        matches!(self, Direction::ReadWrite | Direction::WriteOnly)
    }
}

impl PortConfig {
    /// The OTP port name for `erlang:port_info(P, name)`: the explicit `name`
    /// if set, else the `program` (the fallback for direct construction sites
    /// that do not distinguish the user command from the resolved executable).
    pub fn port_name(&self) -> &str {
        if self.name.is_empty() {
            &self.program
        } else {
            &self.name
        }
    }
}

// ---------------------------------------------------------------------------
// PortMessage
// ---------------------------------------------------------------------------

/// A message produced by the stdout-reader tokio task, to be deposited in
/// the owner process mailbox by the scheduler or poll site.
///
/// OTP message shapes:
/// - `{Port, {data, Bytes}}`: stdout data arrived.
/// - `{Port, eof}`: stdout reached EOF (child closed its write end), only
///   with the `eof` (soft-eof) open_port option.
/// - `{Port, {exit_status, N}}`: child exited with status `N` (only with the
///   `exit_status` option).
/// - `{Port, closed}`: port was closed (by `port_close/1` or owner exit).
/// - `Exit`: the port terminated on natural child EOF without the `eof`
///   option. This payload-free marker always means `normal`; abnormal child
///   status travels separately as `ExitStatus`. It is not a mailbox message:
///   the scheduler converts it into a port-exit signal to the owner
///   (`{'EXIT', Port, Reason}` to a trapping owner, or a silent unlink for a
///   non-trapping owner on a `normal` reason).
#[derive(Debug)]
pub enum PortMessage {
    /// Original completed host read, retained until its Home callback settles.
    #[doc(hidden)]
    ReadEpisode(PreparedPortReadEpisode),
    /// Framing-only read progress, never a BEAM mailbox message.
    #[doc(hidden)]
    ReadProgress,
    /// Stdout data arrived from the child.
    Data(Vec<u8>),
    /// A line-mode data unit: the line bytes plus an `eol` flag. `eol = true`
    /// means the line was terminated by a newline (or is the final newline-
    /// terminated remainder of an over-long line); `eol = false` means the
    /// chunk hit the `{line, L}` length cap or is a trailing partial line at
    /// EOF. Delivered to the owner as `{Port, {data, {eol | noeol, Line}}}`.
    ///
    /// OTP: `erts/emulator/beam/io.c` `deliver_read_message` line-buffer path
    /// wraps the data as `TUPLE2(hp, eol ? am_eol : am_noeol, listp)`.
    LineData {
        /// The line bytes (newline stripped).
        bytes: Vec<u8>,
        /// `true` for a complete (`eol`) line, `false` for a `noeol` chunk.
        eol: bool,
    },
    /// An in-VM `ram_file_drv` command reply, to be delivered to the owner as
    /// `{Port, {data, Reply}}`. The reply head is always a list; the binary
    /// tail (when present) forms the improper-list tail in binary mode or extra
    /// list elements in list mode. See [`crate::ram_file::RamReply`].
    RamReply(crate::ram_file::RamReply),
    /// Child stdout closed (EOF on the pipe). Emitted only with the `eof`
    /// (soft-eof) option; otherwise EOF produces an [`Exit`](Self::Exit).
    Eof,
    /// Child exited with the given status code.
    ExitStatus(i32),
    /// Port was closed (port_close/1 or owner exit).
    Closed,
    /// Bang-op ownership transfer acknowledgement `{Port, connected}`.
    Connected,
    /// The port terminated on natural EOF (no `eof` option).
    ///
    /// Both producers are clean-EOF paths and therefore always mean the atom
    /// `normal`: the spawned-child reader after EOF and the fd-reader after
    /// EOF. Abnormal child status is reported separately as [`ExitStatus`],
    /// and explicit closes use [`Closed`]. The scheduler reconstructs the
    /// `normal` exit reason when it turns this marker into a port-exit signal.
    /// Keeping this variant payload-free also keeps raw VM terms out of the
    /// reader-task channel.
    ///
    /// [`ExitStatus`]: Self::ExitStatus
    /// [`Closed`]: Self::Closed
    Exit,
    /// A linked driver failed after an irreversible host output.
    /// The original port delivery owns this POSIX reason until canonical close.
    DriverExit(&'static str),
}

/// Shared delivery-side signals for a port reader.
#[derive(Clone)]
pub(crate) struct PortDeliverySignals {
    data_notify: Arc<Notify>,
    pending_messages: Arc<AtomicUsize>,
    io_accounting: Arc<IoAccounting>,

    profile_activity: Option<Arc<crate::profile_activity::PortProfileJournal>>,

    profile_active_workers: Arc<AtomicUsize>,
}

impl PortDeliverySignals {
    pub(crate) fn shared(
        data_notify: Arc<Notify>,
        pending_messages: Arc<AtomicUsize>,
        io_accounting: Arc<IoAccounting>,
    ) -> Self {
        Self {
            data_notify,
            pending_messages,
            io_accounting,

            profile_activity: None,

            profile_active_workers: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn isolated(data_notify: Arc<Notify>) -> Self {
        Self {
            data_notify,
            pending_messages: Arc::new(AtomicUsize::new(0)),
            io_accounting: Arc::new(IoAccounting::new()),

            profile_activity: None,

            profile_active_workers: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn with_profile_activity(
        mut self,
        journal: Arc<crate::profile_activity::PortProfileJournal>,
    ) -> Self {
        self.profile_activity = Some(journal);
        self
    }
}

#[derive(Clone)]
struct PortReaderProfile {
    journal: Arc<crate::profile_activity::PortProfileJournal>,
    port: DreamPort,
    active_workers: Arc<AtomicUsize>,
}

/// One original completed host-read source in the existing reader channel.
///
/// The producer remains parked on `rearm` while this exact source resides in
/// the channel, selected FIFO, or accepted Home callback. Output preparation
/// borrows the original cohort; no callback byte accounting is replayed.
#[doc(hidden)]
pub struct PreparedPortReadEpisode {
    raw: Vec<u8>,
    cursor: usize,
    terminal: bool,
    output: Vec<PortMessage>,
    complete: bool,
    started: bool,
    accounting: Option<(Arc<AtomicU64>, Arc<IoAccounting>)>,
    rearm: Option<oneshot::Sender<()>>,
    activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
    incident: Option<Box<dyn std::any::Any + Send>>,
}

impl std::fmt::Debug for PreparedPortReadEpisode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedPortReadEpisode")
            .field("raw_bytes", &self.raw.len())
            .field("cursor", &self.cursor)
            .field("terminal", &self.terminal)
            .finish_non_exhaustive()
    }
}

impl PreparedPortReadEpisode {
    fn current(&self) -> &PortMessage {
        self.output.first().unwrap_or(&PortMessage::ReadProgress)
    }

    pub(crate) fn bind_accounting(&mut self, bytes: Arc<AtomicU64>, io: Arc<IoAccounting>) {
        assert!(self.accounting.is_none());
        self.accounting = Some((bytes, io));
    }

    pub(crate) fn prepare(
        &mut self,
        framing: &mut crate::read_framing::OsReadFraming,
    ) -> Result<(), ()> {
        if !self.output.is_empty() || self.complete {
            return Ok(());
        }
        let step = framing.prepare(&self.raw, self.cursor, self.terminal, self.started)?;
        if step.message.is_some() {
            self.output.try_reserve_exact(1).map_err(|_| ())?;
        }
        // All output and next-state storage admits while both original sources
        // remain unchanged. These byte-only owners have no user destructors.
        *framing = step.next;
        self.cursor = step.cursor;
        if let Some(message) = step.message {
            self.output.push(message);
        }
        self.complete = step.complete;
        self.started = true;
        let (bytes, io) = self.accounting.as_ref().expect("original read accounting");
        bytes.fetch_add(step.input_bytes as u64, Ordering::Relaxed);
        io.record_input(step.input_bytes);
        Ok(())
    }

    pub(crate) fn advance(&mut self) -> bool {
        self.output.clear();
        !self.complete
    }

    pub(crate) fn take_incident(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.incident.take()
    }

    pub(crate) fn retire(mut self, completed: bool) -> std::thread::Result<()> {
        self.retire_sources(completed)
    }

    fn retire_sources(&mut self, completed: bool) -> std::thread::Result<()> {
        fn keep(
            result: std::thread::Result<()>,
            first: &mut Option<Box<dyn std::any::Any + Send>>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        let raw = std::mem::take(&mut self.raw);
        let output = std::mem::take(&mut self.output);
        let accounting = self.accounting.take();
        let rearm = self.rearm.take();
        let activity = self.activity.take();
        let mut incident = self.incident.take();
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(raw))),
            &mut incident,
        );
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(output))),
            &mut incident,
        );
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(accounting))),
            &mut incident,
        );
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity))),
            &mut incident,
        );
        keep(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if completed {
                    if let Some(rearm) = rearm {
                        let _ = rearm.send(());
                    }
                } else {
                    drop(rearm);
                }
            })),
            &mut incident,
        );
        incident.map_or(Ok(()), Err)
    }
}

impl Drop for PreparedPortReadEpisode {
    fn drop(&mut self) {
        // Send refusal and receiver teardown still own this original carrier.
        // Retire each independent source before propagating its first incident.
        if let Err(incident) = self.retire_sources(false) {
            if std::thread::panicking() {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            } else {
                std::panic::resume_unwind(incident);
            }
        }
    }
}

impl PortMessage {
    pub(crate) fn delivery_message(&self) -> &Self {
        match self {
            Self::ReadEpisode(episode) => episode.current(),
            message => message,
        }
    }

    pub(crate) fn clone_delivery(&self) -> Result<Self, dreamvm_term::RegionSetTermBuildRejection> {
        Ok(match self.delivery_message() {
            Self::Data(bytes) => Self::Data(bytes.clone()),
            Self::LineData { bytes, eol } => Self::LineData {
                bytes: bytes.clone(),
                eol: *eol,
            },
            Self::RamReply(reply) => Self::RamReply(reply.clone()),
            Self::Eof => Self::Eof,
            Self::ExitStatus(status) => Self::ExitStatus(*status),
            Self::Closed => Self::Closed,
            Self::Connected => Self::Connected,
            Self::Exit => Self::Exit,
            Self::DriverExit(reason) => Self::DriverExit(reason),
            Self::ReadEpisode(_) | Self::ReadProgress => {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
        })
    }
}

fn completed_read(
    raw: Vec<u8>,
    terminal: bool,
    rearm: Option<oneshot::Sender<()>>,
    activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
    incident: Option<Box<dyn std::any::Any + Send>>,
) -> PortMessage {
    PortMessage::ReadEpisode(PreparedPortReadEpisode {
        raw,
        cursor: 0,
        terminal,
        output: Vec::new(),
        complete: false,
        started: false,
        accounting: None,
        rearm,
        activity,
        incident,
    })
}

async fn publish_read_episode(
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    pending_messages: &AtomicUsize,
    raw: Vec<u8>,
    activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
    incident: Option<Box<dyn std::any::Any + Send>>,
) -> bool {
    let (rearm, resumed) = oneshot::channel();
    if tx
        .send(completed_read(raw, false, Some(rearm), activity, incident))
        .await
        .is_err()
    {
        return false;
    }
    note_message_pending(pending_messages, notify);
    resumed.await.is_ok()
}

// ---------------------------------------------------------------------------
// Port
// ---------------------------------------------------------------------------

/// State for a single open port.
///
/// Holds the `tokio::process::Child` handle (for OS process management),
/// the boxed `dyn AsyncWrite` write handle (for `port_command/2`), and the
/// `mpsc::Receiver` channel from the stdout-reader tokio task.
///
/// A port that reads from the child moves the `Child` into its reader task so
/// that task can reap it after stdout reaches EOF. Its close signal makes that
/// task drop the data descriptor before the command descriptor, then wait for
/// the child without terminating it. A port without a reader keeps the handle
/// here.
pub struct Port {
    /// VM-owned I/O aggregate captured before any background work is spawned.
    io_accounting: Arc<IoAccounting>,

    /// The VM-owned port identifier.
    pub id: DreamPort,

    /// The VM-owned process currently connected to this port.
    ///
    /// Stored as a provenance-carrying DREAM wrapper so that:
    /// - `port_info(Port, connected)` can return the Pid term without needing
    ///   scheduler context to reconstruct it from a raw numeric `u64`.
    /// - `{connect, NewPid}` ownership transfer can update the field directly.
    /// - `close_ports_for_owner` can match by equality rather than integer
    ///   comparison.
    /// - distribution activation updates its canonical projection without
    ///   invalidating the retained local authority.
    pub owner_pid: DreamPid,

    /// The program name / path (for `port_info(name)`).
    pub name: String,

    /// The OS PID of the child process (for `port_info(os_pid)`).
    pub os_pid: Option<u32>,

    /// Whether `{Port, {data, Data}}` payloads are binaries or byte lists.
    pub binary_mode: bool,

    /// Packet framing mode. On the write path (`port_command`), packet 1/2/4
    /// modes prepend a big-endian length header of that many bytes to each
    /// command, matching OTP's `outputv`. `Raw`/`Line` write the payload bytes
    /// unframed.
    pub packet: PacketMode,
    pub(crate) read_framing: crate::read_framing::OsReadFraming,

    /// The port's write handle (the `port_command/2` output stream).
    ///
    /// Boxed as `dyn AsyncWrite` so it can hold either a spawn port's child
    /// stdin (`tokio::process::ChildStdin`) or an `{fd, In, Out}` port's `Out`
    /// stream (e.g. `tokio::io::Stdout`) behind one field.
    ///
    /// Wrapped in `Arc<AsyncMutex<Option<_>>>` so that a `trap_io` future can
    /// borrow it across an `.await` point without holding an exclusive reference
    /// to `Port`.  `None` after the port is closed or after a write error
    /// (broken pipe).
    pub stdin: Arc<AsyncMutex<Option<Box<dyn AsyncWrite + Send + Unpin>>>>,

    /// Pending messages from the stdout-reader task.
    pub messages: mpsc::Receiver<PortMessage>,

    /// The child process handle when no reader task owns it. `None` for a
    /// reading port and after `close()` has been called.
    pub child: Option<Child>,

    /// Signals a reader task to close its data and command descriptors.
    ///
    /// The task owns the data descriptor, so explicit close must go through
    /// this channel instead of merely dropping the table entry. `None` for a
    /// spawn port without a reader.
    close_tx: Option<oneshot::Sender<oneshot::Sender<()>>>,

    /// Runtime that admitted this port's reader and descriptor-close tasks.
    ///
    /// Final scheduler destruction may run outside an entered Tokio context.
    /// Retaining the admitting handle lets that terminal still order reader
    /// shutdown before command-descriptor closure instead of relying on table
    /// entry drop.
    close_handle: tokio::runtime::Handle,
    // Present only for the selected linked file driver. It has no async writer
    // or child; the existing message channel retains its once-only failure.
    trace_file: Option<(
        crate::file_tracer::FileTracer,
        mpsc::Sender<PortMessage>,
        PortDeliverySignals,
    )>,

    /// Whether the port has been marked as closed (eof or explicit close).
    pub closed: bool,

    /// Count of bytes read from the child's stdout/stderr. Surfaced by
    /// `port_info(P, input)`.
    ///
    /// Shared with the stdout/stderr reader tokio tasks via `Arc` so they can
    /// accumulate from a background context. OTP: `prt->bytes_in`, incremented
    /// in the driver-output path. In line mode this is the raw byte count,
    /// including delimiters that are stripped from delivered line units.
    ///
    /// Packet headers are excluded; raw and packet modes count delivered data
    /// bytes, while line mode counts the raw bytes entering the line buffer.
    pub bytes_in: Arc<AtomicU64>,

    /// Count of bytes Erlang has output to the port: data written to the
    /// child's stdin via the `port_command`/write path. Surfaced by
    /// `port_info(P, output)`.
    ///
    /// OTP: `prt->bytes_out`, incremented in the port-command output path by
    /// the command payload length.
    pub bytes_out: Arc<AtomicU64>,

    /// The output-queue busy watermarks for this port (from
    /// `{busy_limits_port, _}`; default `high = 8192`, `low = 4096`).
    ///
    /// OTP: `prt->..._watermark`, set in `erts_open_driver` from
    /// `opts.{low,high}_watermark`.
    pub busy_limits: BusyLimits,

    /// The port's live output-queue size in bytes: command payload framed and
    /// enqueued by `port_command/2` but not yet flushed to the child's stdin /
    /// the `Out` stream. Incremented at enqueue, decremented once the write
    /// future flushes. Surfaced by `port_info(P, queue_size)`.
    ///
    /// Shared with the write future (which runs on a tokio reactor thread) via
    /// `Arc` so the drain (decrement) is observable to the scheduler that reads
    /// `queue_size` and to sibling writers gating on the busy watermark.
    ///
    /// OTP: `erts_port_ioq_size` (the driver output-queue byte count).
    pub out_queue_bytes: Arc<AtomicU64>,

    /// The busy flag: `true` while the output queue is over the high watermark
    /// and the port is refusing new senders (they suspend until it drains).
    ///
    /// Set when [`Self::write`] enqueues past `busy_limits.high`; cleared when
    /// the write future drains the queue to `<= busy_limits.low`, which then
    /// wakes every sender parked on [`Self::busy_notify`].
    ///
    /// OTP: `ERTS_PTS_FLG_BUSY_PORT` in `prt->sched.flags`.
    pub busy: Arc<AtomicBool>,

    /// Wakeup for senders parked on this port because it was busy. Fired by the
    /// write future when the queue drains below the low watermark and the busy
    /// flag clears, so parked writers re-check and proceed.
    ///
    /// OTP: `erts_port_resume_procs` resumes the round-robin suspend list;
    /// DREAM parks the senders as async traps awaiting this `Notify` rather
    /// than moving them through a per-port `ErtsProcList`.
    pub busy_notify: Arc<Notify>,

    /// Command-side close gate shared with writers waiting on a busy port.
    ///
    /// Explicit or owner close sets the gate before waking waiters. A command
    /// that had not yet entered the output queue then completes as an error
    /// without enqueueing after the destructive close boundary.
    command_closed: Arc<AtomicBool>,

    /// Admission order for selected OS commands and trace Port events.
    selected_write_order: Arc<SelectedPortWriteOrder>,
    /// Shared source queue for selected OS worker runnable transitions.
    profile_activity: Option<Arc<crate::profile_activity::PortProfileJournal>>,
    /// Count of admitted OS write workers on this exact port.
    profile_active_workers: Arc<AtomicUsize>,
}

impl Port {
    pub(crate) fn open_trace_file(
        path: &str,
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        signals: PortDeliverySignals,
    ) -> std::io::Result<Self> {
        let file = crate::file_tracer::FileTracer::open(path)?;
        let (tx, rx) = mpsc::channel(1);
        Ok(Self {
            io_accounting: Arc::clone(&signals.io_accounting),
            id,
            owner_pid,
            name: config.port_name().to_owned(),
            os_pid: None,
            binary_mode: config.binary_mode,
            packet: PacketMode::Raw,
            read_framing: crate::read_framing::OsReadFraming::new(PacketMode::Raw),
            stdin: Arc::new(AsyncMutex::new(None)),
            messages: rx,
            child: None,
            close_tx: None,
            close_handle: handle.clone(),
            trace_file: Some((file, tx, signals.clone())),
            closed: false,
            bytes_in: Arc::new(AtomicU64::new(0)),
            bytes_out: Arc::new(AtomicU64::new(0)),
            busy_limits: BusyLimits::DISABLED,
            out_queue_bytes: Arc::new(AtomicU64::new(0)),
            busy: Arc::new(AtomicBool::new(false)),
            busy_notify: Arc::new(Notify::new()),
            command_closed: Arc::new(AtomicBool::new(false)),
            selected_write_order: Arc::new(SelectedPortWriteOrder::default()),
            profile_activity: None,
            profile_active_workers: Arc::clone(&signals.profile_active_workers),
        })
    }

    pub(crate) fn is_file_tracer(&self) -> bool {
        self.trace_file.is_some()
    }

    pub(crate) fn file_tracer_is_live(&self) -> bool {
        !self.closed
            && self
                .trace_file
                .as_ref()
                .is_some_and(|(file, _, _)| file.is_live())
    }

    pub(crate) fn write_file_trace(&mut self, payload: &[u8]) {
        let Some((file, terminal, signals)) = self.trace_file.as_mut() else {
            unreachable!("a prepared file output keeps its original driver");
        };
        if !file.is_live() {
            return;
        }
        match file.write(payload) {
            Ok(()) => {
                self.bytes_out
                    .fetch_add(payload.len() as u64, Ordering::Relaxed);
                self.io_accounting.record_output(payload.len());
            }
            Err(error) => {
                let reason = error
                    .raw_os_error()
                    .and_then(crate::errno::errno_name)
                    .unwrap_or("eio");
                // The original channel has exactly one reserved terminal seat,
                // created at file admission, and no reader or other producer.
                terminal
                    .try_send(PortMessage::DriverExit(reason))
                    .expect("one failed file driver publishes its terminal once");
                note_message_pending(&signals.pending_messages, &signals.data_notify);
            }
        }
    }

    /// Bind this selected OS port to its table's retained activity source.
    pub(crate) fn bind_profile_activity(
        &mut self,
        journal: Arc<crate::profile_activity::PortProfileJournal>,
    ) {
        assert!(
            self.profile_activity.is_none(),
            "port activity is bound once"
        );
        self.profile_activity = Some(journal);
    }

    /// Shared runnable-port count for command, reader, and immediate driver
    /// callbacks on this exact OS port.
    pub(crate) fn profile_active_workers(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.profile_active_workers)
    }

    /// Prepare a generic local OS port as one `enif_port_command` trace sink.
    /// No process attribution or lexical trap is needed for this NIF command.
    /// The host worker stays behind a private start latch until the complete
    /// mixed Process/Port trace cohort has admitted.
    pub(crate) fn prepare_selected_trace_write(
        &self,
        mut payload: Vec<u8>,
    ) -> Result<PreparedSelectedTraceOsWrite, (SelectedPortWriteError, Vec<u8>)> {
        if self.closed || self.command_closed.load(Ordering::Acquire) {
            return Err((SelectedPortWriteError::Badarg, payload));
        }
        let payload_len = payload.len();
        let packet_header_len =
            match frame_packet_output_in_place_selected(self.packet, &mut payload) {
                Ok(header) => header,
                Err(error) => return Err((error, payload)),
            };
        let (start, ready) = oneshot::channel::<(SelectedPortWriteTurn, Vec<u8>)>();
        let stdin = Arc::clone(&self.stdin);
        let bytes_out = Arc::clone(&self.bytes_out);
        let out_queue_bytes = Arc::clone(&self.out_queue_bytes);
        let busy = Arc::clone(&self.busy);
        let busy_notify = Arc::clone(&self.busy_notify);
        let command_closed = Arc::clone(&self.command_closed);
        let limits = self.busy_limits;
        let profile_activity = match self.profile_activity.as_ref() {
            Some(journal) => {
                match journal.reserve(self.id.clone(), Arc::clone(&self.profile_active_workers)) {
                    Ok(activity) => Some(activity),
                    Err(()) => return Err((SelectedPortWriteError::SystemLimit, payload)),
                }
            }
            None => None,
        };
        let worker_profile_activity = profile_activity.clone();
        self.close_handle.spawn(async move {
            let _profile_activity = worker_profile_activity;
            let Ok((mut turn, framed)) = ready.await else {
                return;
            };
            let payload_len = framed
                .len()
                .checked_sub(packet_header_len)
                .expect("the completed frame retains its original packet header");
            let queued_len = framed.len() as u64;
            turn.wait().await;
            if !command_closed.load(Ordering::Acquire) {
                let mut guard = stdin.lock().await;
                if let Some(output) = guard.as_mut() {
                    if output.write_all(&framed).await.is_ok() && output.flush().await.is_ok() {
                        bytes_out.fetch_add(payload_len as u64, Ordering::Relaxed);
                    } else {
                        *guard = None;
                    }
                }
            }
            let remaining = out_queue_bytes
                .fetch_sub(queued_len, Ordering::AcqRel)
                .saturating_sub(queued_len);
            if !limits.is_disabled()
                && remaining <= limits.low
                && busy.swap(false, Ordering::AcqRel)
            {
                busy_notify.notify_waiters();
            }
        });
        Ok(PreparedSelectedTraceOsWrite {
            start,
            framed: payload,
            packet_header_len,
            payload_len,
            order: Arc::clone(&self.selected_write_order),
            turn: PreparedSelectedPortWriteTurn::new(),
            io_accounting: Arc::clone(&self.io_accounting),
            out_queue_bytes: Arc::clone(&self.out_queue_bytes),
            busy: Arc::clone(&self.busy),
            limits,
            profile_activity,
        })
    }

    /// Spawn a child process and return a [`Port`] + the background reader task
    /// via the message channel.
    ///
    /// Spawning is synchronous from the caller's perspective: `tokio::process::Command`
    /// is used inside the tokio runtime context provided by `handle`.
    ///
    /// The stdout-reader task is spawned on `handle`; it exits when the child
    /// closes its stdout.
    ///
    /// `data_notify` is a shared `Notify` the reader task fires after each
    /// successful channel send. The scheduler's idle-park path
    /// (`park_until_next_timer`) awaits this notify so it wakes immediately when
    /// port data arrives rather than sleeping until the next timer deadline or
    /// 1 ms spin expiry.
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` and the `open_driver`
    /// port-open path.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the OS process cannot be spawned (the
    /// executable does not exist, permissions denied, etc.) or if descriptor
    /// setup fails.
    pub fn spawn(
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        data_notify: Arc<Notify>,
    ) -> Result<Self, std::io::Error> {
        let environment = EnvStore::from_host();
        Self::spawn_with_pending_counter(
            config,
            id,
            owner_pid,
            handle,
            PortDeliverySignals::isolated(data_notify),
            &environment,
        )
    }

    /// Spawn a child process, sharing a table-level pending-message counter.
    pub(crate) fn spawn_with_pending_counter(
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        signals: PortDeliverySignals,
        environment: &EnvStore,
    ) -> Result<Self, std::io::Error> {
        use tokio::process::Command;

        // Build the tokio command. `arg0` changes the argument-vector label,
        // not the executable selected by `Command::new`.
        let mut cmd = Command::new(&config.program);
        // A port owns descriptors, not the lifetime of the external program.
        // OTP's Unix spawn driver does not promise to kill the child when the
        // port closes. Tokio retains its default `kill_on_drop(false)` so a
        // child can observe command EOF and continue running.
        cmd.args(&config.args);

        #[cfg(unix)]
        if let Some(arg0) = &config.arg0 {
            cmd.arg0(arg0);
        }
        #[cfg(not(unix))]
        if config.arg0.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "explicit child argv[0] is not supported on this platform",
            ));
        }

        // Tokio's owned anonymous-pipe wrappers must be registered while the
        // selected runtime is entered. This is also the context child spawning
        // needs for its SIGCHLD registration.
        let _enter = handle.enter();

        let mut mapped_stdin: Option<Box<dyn AsyncWrite + Send + Unpin>> = None;
        let mut mapped_stdout: Option<Box<dyn AsyncRead + Send + Unpin>> = None;

        match config.spawn_io {
            SpawnIo::Stdio => {
                if config.direction.writes() {
                    cmd.stdin(Stdio::piped());
                } else {
                    cmd.stdin(Stdio::inherit());
                }

                if config.direction.reads() {
                    if config.stderr_to_stdout {
                        #[cfg(unix)]
                        {
                            use tokio::net::unix::pipe::Receiver;

                            // OTP dup2s stderr onto stdout before exec. Map
                            // both descriptors to clones of one pipe writer so
                            // their byte ordering and framing are genuinely one
                            // stream, rather than racing two reader tasks.
                            let (parent_data, child_data) =
                                rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
                            let child_stderr = child_data.as_fd().try_clone_to_owned()?;
                            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
                            cmd.fd_mappings(vec![
                                FdMapping {
                                    parent_fd: child_data,
                                    child_fd: 1,
                                },
                                FdMapping {
                                    parent_fd: child_stderr,
                                    child_fd: 2,
                                },
                            ])
                            .map_err(|_| {
                                std::io::Error::new(
                                    std::io::ErrorKind::InvalidInput,
                                    "duplicate child file-descriptor mapping",
                                )
                            })?;
                            mapped_stdout = Some(Box::new(Receiver::from_owned_fd(parent_data)?));
                        }
                        #[cfg(not(unix))]
                        {
                            cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
                        }
                    } else {
                        cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
                    }
                } else {
                    cmd.stdout(Stdio::inherit());
                    if config.stderr_to_stdout {
                        #[cfg(unix)]
                        {
                            // A non-reading port still gives the child a real
                            // fd-level stderr-to-stdout merge; it simply does
                            // not route that stream back to the port owner.
                            let stdout = std::io::stdout().as_fd().try_clone_to_owned()?;
                            cmd.stderr(Stdio::from(stdout));
                        }
                        #[cfg(not(unix))]
                        cmd.stderr(Stdio::inherit());
                    } else {
                        cmd.stderr(Stdio::inherit());
                    }
                }
            }
            SpawnIo::FileDescriptors3And4 => {
                // OTP's `nouse_stdio` child setup leaves descriptors 0 and 1
                // inherited, maps the port command pipe to descriptor 3, and
                // maps the port data pipe to descriptor 4. `command-fds`
                // encapsulates the otherwise-unsafe pre-exec dup2 sequence.
                #[cfg(unix)]
                {
                    use tokio::net::unix::pipe::{Receiver, Sender};

                    if config.stderr_to_stdout {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "stderr_to_stdout and nouse_stdio are mutually exclusive",
                        ));
                    }
                    cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit());
                    cmd.stderr(Stdio::inherit());
                    let mut mappings = Vec::with_capacity(2);
                    if config.direction.writes() {
                        let (child_commands, parent_commands) =
                            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
                        mappings.push(FdMapping {
                            parent_fd: child_commands,
                            child_fd: 3,
                        });
                        mapped_stdin = Some(Box::new(Sender::from_owned_fd(parent_commands)?));
                    }
                    if config.direction.reads() {
                        let (parent_data, child_data) =
                            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
                        mappings.push(FdMapping {
                            parent_fd: child_data,
                            child_fd: 4,
                        });
                        mapped_stdout = Some(Box::new(Receiver::from_owned_fd(parent_data)?));
                    }
                    cmd.fd_mappings(mappings).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "duplicate child file-descriptor mapping",
                        )
                    })?;
                }
                #[cfg(not(unix))]
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "nouse_stdio port communication is not supported on this platform",
                ));
            }
        }

        if let Some(cd) = &config.cd {
            cmd.current_dir(cd);
        }

        // Base environment: the VM-owned env table, NOT the C environ.
        //
        // `os:putenv/2` writes the owning VM's `EnvStore`
        // rather than the global C environ -- mutating `environ` from a multi-
        // scheduler VM would be unsound (`std::env::set_var` is `unsafe` in
        // edition 2024).  So a child must take its base environment from that
        // table, otherwise `os:putenv("K","V")` followed by
        // `open_port({spawn, ...})` would not show `K` to the child. We clear
        // the inherited environ and re-seed from the table snapshot. Normal VM
        // construction samples `std::env::vars_os()` once, before any BIF changes.
        //
        // OTP: the port driver spawns the child with the global `erts_osenv_t`
        // (`erts/emulator/sys/unix/sys_drivers.c` `open_driver`) as the base,
        // then merges the per-port `{env, [...]}` overrides on top.
        cmd.env_clear();
        for (key, val) in environment.snapshot() {
            cmd.env(key, val);
        }

        // Apply environment overrides from the `{env, [...]}` option on top of
        // the table base.
        //
        // OTP: `erts/emulator/sys/unix/sys_drivers.c` `open_driver` passes
        // each `{Key, Val}` pair to the child's environment; `{Key, false}`
        // removes the variable from the inherited set.
        for (key, val) in &config.env {
            match val {
                Some(v) => {
                    cmd.env(key, v);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }

        // `tokio::process::Command::spawn` is synchronous (it calls
        // `std::process::Command::spawn` internally -- fork/exec -- with no
        // async I/O). The original `handle.block_on(async { cmd.spawn() })`
        // wrapper was unnecessary. We just need a runtime context active so
        // tokio can register the child process for SIGCHLD handling; `enter`
        // does that without driving any futures.
        //
        // OTP: `open_port` returns synchronously once the OS fork succeeds
        // (`erts/emulator/beam/io.c` `open_driver`); there is no yield.
        let mut child = cmd.spawn()?;

        let os_pid = child.id();
        // Box the child's stdin into the shared `dyn AsyncWrite` write slot so
        // it sits behind the same field as an `{fd, _, _}` port's write stream.
        let stdin: Option<Box<dyn AsyncWrite + Send + Unpin>> = mapped_stdin.or_else(|| {
            child
                .stdin
                .take()
                .map(|stream| Box::new(stream) as Box<dyn AsyncWrite + Send + Unpin>)
        });
        let stdin = Arc::new(AsyncMutex::new(stdin));
        let stdout: Option<Box<dyn AsyncRead + Send + Unpin>> = mapped_stdout.or_else(|| {
            child
                .stdout
                .take()
                .map(|stream| Box::new(stream) as Box<dyn AsyncRead + Send + Unpin>)
        });
        // Create channel for messages from the reader task.
        let (tx, rx) = mpsc::channel::<PortMessage>(64);

        // Byte counters for `port_info(P, input | output)`. `bytes_in` is
        // shared with the stdout/stderr reader tasks so they can accumulate
        // delivered-data lengths from their background context; `bytes_out` is
        // incremented on the write path (`Port::write`).
        let bytes_in = Arc::new(AtomicU64::new(0));
        let bytes_out = Arc::new(AtomicU64::new(0));
        let busy_limits = config.busy_limits_port;
        let out_queue_bytes = Arc::new(AtomicU64::new(0));
        let busy = Arc::new(AtomicBool::new(false));
        let busy_notify = Arc::new(Notify::new());
        let command_closed = Arc::new(AtomicBool::new(false));

        // Spawn the stdout-reader task.
        //
        // The task applies the packet framing mode and:
        // 1. Reads stdout into Data messages (framed per `config.packet`).
        // 2. With `exit_status`, awaits child.wait() and emits ExitStatus.
        //    Without it, pipe EOF is reported before the child exits.
        // 3. With the `eof` (soft-eof) option emits `Eof` and the port
        //    stays open; without it emits `Exit(Normal)` -- the port-exit
        //    signal the scheduler delivers to the owner and then terminates the
        //    port. `exit_status` and the exit signal are independent: with
        //    `exit_status` the `ExitStatus` message precedes the `Exit` signal.
        // 4. Reaps a child that was not already awaited for `exit_status`.
        //
        // OTP: `erts/emulator/beam/io.c` `deliver_read_message` line 3353;
        // `driver_failure_eof` / `erts_deliver_port_exit` for the EOF signal.
        if let Some(stdout) = stdout {
            let (close_tx, mut close_rx) = oneshot::channel::<oneshot::Sender<()>>();
            let want_eof = config.eof;
            let want_exit_status = config.exit_status;
            let packet_mode = config.packet;
            // Move the child into the reader task so it can await wait() after
            // stdout reaches EOF. `Port::close()` signals this task to close
            // both descriptors and wait without killing the child.
            let mut child_for_task = child;
            let notify_for_task = Arc::clone(&signals.data_notify);
            let bytes_in_for_task = Arc::clone(&bytes_in);
            let pending_for_task = Arc::clone(&signals.pending_messages);
            let io_accounting_for_task = Arc::clone(&signals.io_accounting);

            let reader_profile =
                signals
                    .profile_activity
                    .as_ref()
                    .map(|journal| PortReaderProfile {
                        journal: Arc::clone(journal),
                        port: id.clone(),
                        active_workers: Arc::clone(&signals.profile_active_workers),
                    });
            handle.spawn(async move {
                let mut read = Box::pin(read_stdout_framed(
                    stdout,
                    packet_mode,
                    &tx,
                    &notify_for_task,
                    &bytes_in_for_task,
                    &pending_for_task,
                    &io_accounting_for_task,
                    reader_profile.as_ref(),
                ));
                let deferred = tokio::select! {
                    biased;
                    request = &mut close_rx => {
                        // Dropping the read future releases stdout before the
                        // acknowledgement lets close release stdin.
                        drop(read);
                        if let Ok(data_closed) = request {
                            let _ = data_closed.send(());
                        }
                        let _ = child_for_task.wait().await;
                        return;
                    }
                    result = &mut read => result,
                };
                // Prevent a close request from landing after the read branch
                // won. If one was already queued, acknowledge it only after
                // dropping the completed read future.
                close_rx.close();
                if let Ok(data_closed) = close_rx.try_recv() {
                    drop(read);
                    let _ = data_closed.send(());
                    let _ = child_for_task.wait().await;
                    return;
                }
                drop(read);
                let Some(deferred) = deferred else {
                    return;
                };

                // OTP waits for the process only when it needs an exit status.
                // Otherwise EOF belongs to the data pipe and is delivered
                // immediately even if the child keeps running.
                // `sys_drivers.c::port_inp_failure` represents this with
                // `dd->alive == 1` only for an exit-status port.
                if want_exit_status {
                    let exit_code = match child_for_task.wait().await {
                        Ok(status) => port_exit_status(status),
                        Err(_) => -1,
                    };
                    if tx.send(PortMessage::ExitStatus(exit_code)).await.is_ok() {
                        note_message_pending(&pending_for_task, &notify_for_task);
                    }
                }

                // OTP flushes a line buffer from driver_failure_eof, after an
                // optional exit-status report and before EOF / port exit.
                for message in deferred {
                    if tx.send(message).await.is_err() {
                        return;
                    }
                    note_message_pending(&pending_for_task, &notify_for_task);
                }

                if want_eof {
                    // `eof` (soft-eof) option: deliver the `{Port, eof}`
                    // message and suppress the port-exit signal. OTP:
                    // `driver_failure_term` with the `SOFT_EOF` state flag
                    // delivers `am_eof` and does *not* call
                    // `erts_deliver_port_exit` (`io.c` line 3955).
                    if tx.send(PortMessage::Eof).await.is_ok() {
                        note_message_pending(&pending_for_task, &notify_for_task);
                    }
                } else {
                    // No `eof` option: the port terminates on EOF and the
                    // owner receives a port-exit signal with reason `normal`.
                    if tx.send(PortMessage::Exit).await.is_ok() {
                        note_message_pending(&pending_for_task, &notify_for_task);
                    }
                }

                if !want_exit_status {
                    // End the delivery task now. Reaping remains detached so
                    // the queued EOF / exit is observable while the child is
                    // still alive.
                    drop(tokio::spawn(async move {
                        let _ = child_for_task.wait().await;
                    }));
                }
            });

            return Ok(Self {
                io_accounting: signals.io_accounting,
                id,
                owner_pid,
                name: config.port_name().to_string(),
                os_pid,
                binary_mode: config.binary_mode,
                packet: config.packet,
                read_framing: crate::read_framing::OsReadFraming::new(config.packet),
                stdin,
                messages: rx,
                child: None, // child moved into reader task
                close_tx: Some(close_tx),

                close_handle: handle.clone(),
                trace_file: None,
                closed: false,
                bytes_in,
                bytes_out,
                busy_limits,
                out_queue_bytes,
                busy,
                busy_notify,
                command_closed,

                selected_write_order: Arc::new(SelectedPortWriteOrder::default()),

                profile_activity: None,

                profile_active_workers: Arc::clone(&signals.profile_active_workers),
            });
        }

        Ok(Self {
            io_accounting: signals.io_accounting,
            id,
            owner_pid,
            name: config.port_name().to_string(),
            os_pid,
            binary_mode: config.binary_mode,
            packet: config.packet,
            read_framing: crate::read_framing::OsReadFraming::new(config.packet),
            stdin,
            messages: rx,
            child: Some(child),
            close_tx: None,

            close_handle: handle.clone(),
            trace_file: None,
            closed: false,
            bytes_in,
            bytes_out,
            busy_limits,
            out_queue_bytes,
            busy,
            busy_notify,
            command_closed,

            selected_write_order: Arc::new(SelectedPortWriteOrder::default()),

            profile_activity: None,

            profile_active_workers: Arc::clone(&signals.profile_active_workers),
        })
    }

    /// Open a non-spawning port backed by an already-open read stream (`In`)
    /// and write stream (`Out`): the `open_port({fd, In, Out}, Opts)` port
    /// type.
    ///
    /// Unlike [`Self::spawn`] there is no child process: `In` is drained by the
    /// same framing reader task a spawn port uses for child stdout (so `eof`,
    /// `binary`, `{packet, N}`, and `line` opts behave identically), and `Out`
    /// is stored in the write slot so `port_command/2` writes to it. The
    /// motivating consumer is `peer:io_server/0`, whose control channel is
    /// `open_port({fd, 0, 1}, [eof, binary])` over the VM's own stdin/stdout.
    ///
    /// `read` / `write` are owned async stream handles (no raw-fd ownership is
    /// asserted here). [`Self::open_fd`] resolves the integer descriptors
    /// `In`/`Out` to safe std/tokio stdio handles; tests drive a real owned
    /// pipe pair through this constructor directly.
    ///
    /// OTP: the `fd` driver wraps a pair of already-open descriptors with the
    /// same port-message machinery as a spawn port, minus process management.
    pub fn open_fd_streams<R>(
        read: R,
        write: Box<dyn AsyncWrite + Send + Unpin>,
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        data_notify: Arc<Notify>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        Self::open_fd_streams_with_io_accounting(
            read,
            write,
            config,
            id,
            owner_pid,
            handle,
            data_notify,
            Arc::new(IoAccounting::new()),
        )
    }

    /// Open an fd-backed port and explicitly bind its async I/O to one VM.
    #[allow(clippy::too_many_arguments)]
    pub fn open_fd_streams_with_io_accounting<R>(
        read: R,
        write: Box<dyn AsyncWrite + Send + Unpin>,
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        data_notify: Arc<Notify>,
        io_accounting: Arc<IoAccounting>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        Self::open_fd_streams_with_pending_counter(
            read,
            write,
            config,
            id,
            owner_pid,
            handle,
            PortDeliverySignals::shared(data_notify, Arc::new(AtomicUsize::new(0)), io_accounting),
        )
    }

    /// Open an already-backed fd port, sharing a table-level pending counter.
    pub(crate) fn open_fd_streams_with_pending_counter<R>(
        read: R,
        write: Box<dyn AsyncWrite + Send + Unpin>,
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        signals: PortDeliverySignals,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<PortMessage>(64);
        let bytes_in = Arc::new(AtomicU64::new(0));
        let bytes_out = Arc::new(AtomicU64::new(0));
        let stdin = Arc::new(AsyncMutex::new(Some(write)));
        let (close_tx, mut close_rx) = oneshot::channel::<oneshot::Sender<()>>();

        // Spawn the reader task over the `In` stream, reusing the shared packet
        // framing. There is no child to reap, so the post-EOF tail is just the
        // `eof`/exit decision:
        // - with the `eof` (soft-eof) option: deliver `{Port, eof}` and keep
        //   the port open;
        // - without it: deliver a normal port-exit signal and terminate.
        // This mirrors the spawn EOF path (`Self::spawn`) minus `child.wait()`
        // and the `exit_status` message (an fd port has no process exit code).
        let want_eof = config.eof;
        let packet_mode = config.packet;
        let notify_for_task = Arc::clone(&signals.data_notify);
        let bytes_in_for_task = Arc::clone(&bytes_in);
        let pending_for_task = Arc::clone(&signals.pending_messages);
        let io_accounting_for_task = Arc::clone(&signals.io_accounting);

        let reader_profile = signals
            .profile_activity
            .as_ref()
            .map(|journal| PortReaderProfile {
                journal: Arc::clone(journal),
                port: id.clone(),
                active_workers: Arc::clone(&signals.profile_active_workers),
            });
        handle.spawn(async move {
            let mut read = Box::pin(read_stdout_framed(
                read,
                packet_mode,
                &tx,
                &notify_for_task,
                &bytes_in_for_task,
                &pending_for_task,
                &io_accounting_for_task,
                reader_profile.as_ref(),
            ));
            let deferred = tokio::select! {
                biased;
                request = &mut close_rx => {
                    drop(read);
                    if let Ok(data_closed) = request {
                        let _ = data_closed.send(());
                    }
                    return;
                }
                result = &mut read => result,
            };
            close_rx.close();
            if let Ok(data_closed) = close_rx.try_recv() {
                drop(read);
                let _ = data_closed.send(());
                return;
            }
            drop(read);
            let Some(deferred) = deferred else {
                return;
            };
            for message in deferred {
                if tx.send(message).await.is_err() {
                    return;
                }
                note_message_pending(&pending_for_task, &notify_for_task);
            }
            if want_eof {
                if tx.send(PortMessage::Eof).await.is_ok() {
                    note_message_pending(&pending_for_task, &notify_for_task);
                }
            } else if tx.send(PortMessage::Exit).await.is_ok() {
                note_message_pending(&pending_for_task, &notify_for_task);
            }
        });

        Self {
            io_accounting: signals.io_accounting,
            id,
            owner_pid,
            name: config.port_name().to_string(),
            os_pid: None,
            binary_mode: config.binary_mode,
            packet: config.packet,
            read_framing: crate::read_framing::OsReadFraming::new(config.packet),
            stdin,
            messages: rx,
            child: None,
            close_tx: Some(close_tx),

            close_handle: handle.clone(),
            trace_file: None,
            closed: false,
            bytes_in,
            bytes_out,
            busy_limits: config.busy_limits_port,
            out_queue_bytes: Arc::new(AtomicU64::new(0)),
            busy: Arc::new(AtomicBool::new(false)),
            busy_notify: Arc::new(Notify::new()),
            command_closed: Arc::new(AtomicBool::new(false)),

            selected_write_order: Arc::new(SelectedPortWriteOrder::default()),

            profile_activity: None,

            profile_active_workers: Arc::clone(&signals.profile_active_workers),
        }
    }

    /// Resolve the integer descriptors of `open_port({fd, In, Out}, Opts)` to
    /// safe stdio stream handles and build the port via [`Self::open_fd_streams`].
    ///
    /// Only the process's inherited standard descriptors have a safe wrapper in
    /// std/tokio: `In = 0` maps to stdin; `Out = 1` maps to stdout, `Out = 2`
    /// maps to stderr. These cover the sole in-tree consumer, `peer:io_server/0`'s
    /// `open_port({fd, 0, 1}, ...)`. Wrapping an arbitrary inherited descriptor
    /// by number requires `unsafe` (`std::os::fd::FromRawFd`), which this crate
    /// forbids (`#![forbid(unsafe_code)]`). Such a descriptor returns
    /// `ErrorKind::Unsupported`, which the BIF surface maps to `badarg`: a loud,
    /// visible failure rather than a silent divergence.
    ///
    /// OTP: the `fd` driver accepts any pair of open descriptors; DREAM's safe
    /// subset is the standard trio, which is all the BEAM consumers in scope use.
    ///
    /// # Errors
    ///
    /// Returns `ErrorKind::Unsupported` when `in_fd` is not 0 or `out_fd` is
    /// not 1 or 2, since only the standard trio has safe wrappers.
    pub fn open_fd(
        in_fd: i64,
        out_fd: i64,
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        data_notify: Arc<Notify>,
    ) -> Result<Self, std::io::Error> {
        Self::open_fd_with_pending_counter(
            in_fd,
            out_fd,
            config,
            id,
            owner_pid,
            handle,
            PortDeliverySignals::isolated(data_notify),
        )
    }

    /// Resolve fd descriptors and share a table-level pending-message counter.
    pub(crate) fn open_fd_with_pending_counter(
        in_fd: i64,
        out_fd: i64,
        config: &PortConfig,
        id: DreamPort,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
        signals: PortDeliverySignals,
    ) -> Result<Self, std::io::Error> {
        use std::io::{Error, ErrorKind};

        if in_fd != 0 {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "open_port({fd, In, Out}): only In = 0 (inherited stdin) can be \
                 wrapped without unsafe",
            ));
        }
        let write: Box<dyn AsyncWrite + Send + Unpin> = match out_fd {
            1 => Box::new(tokio::io::stdout()),
            2 => Box::new(tokio::io::stderr()),
            _ => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "open_port({fd, In, Out}): only Out = 1 (stdout) or 2 \
                     (stderr) can be wrapped without unsafe",
                ));
            }
        };
        Ok(Self::open_fd_streams_with_pending_counter(
            tokio::io::stdin(),
            write,
            config,
            id,
            owner_pid,
            handle,
            signals,
        ))
    }

    /// Copy and write a borrowed selected payload without a legacy exception.
    #[doc(hidden)]
    pub fn write(&mut self, data: &[u8]) -> Result<PortWrite, SelectedPortWriteError> {
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(data.len())
            .map_err(|_| SelectedPortWriteError::SystemLimit)?;
        owned.extend_from_slice(data);
        self.write_owned(owned)
    }

    /// Write an owned selected payload without a process-local error value.
    pub(crate) fn write_owned(
        &mut self,
        data: Vec<u8>,
    ) -> Result<PortWrite, SelectedPortWriteError> {
        let already_busy = self.read_busy_flag();
        self.write_owned_with_busy_snapshot(data, already_busy)
    }

    /// Snapshot the selected busy edge before applying `nosuspend`.
    pub(crate) fn selected_busy_snapshot(&self) -> bool {
        self.read_busy_flag()
    }

    /// Write selected bytes using one already-observed busy state.
    pub(crate) fn write_owned_with_busy_snapshot(
        &mut self,
        data: Vec<u8>,
        already_busy: bool,
    ) -> Result<PortWrite, SelectedPortWriteError> {
        let payload_len = data.len();
        let framed = frame_packet_output_owned_selected(self.packet, data)?;
        self.io_accounting.record_output(payload_len);
        self.write_framed(framed, payload_len, already_busy)
    }

    /// Prepare an OS-port write whose worker remains dormant until commit.
    pub(crate) fn prepare_owned_with_busy_snapshot(
        &self,
        data: Vec<u8>,
        already_busy: bool,
    ) -> Result<PreparedSelectedPortWrite, SelectedPortWriteError> {
        if dreamvm_resources::async_bif::owning_pid_attribution().is_none() {
            return Err(SelectedPortWriteError::SystemLimit);
        }
        let payload_len = data.len();
        let framed = frame_packet_output_owned_selected(self.packet, data)?;
        let queued_len = framed.len() as u64;
        let limits = self.busy_limits;
        let stdin = Arc::clone(&self.stdin);
        let bytes_out = Arc::clone(&self.bytes_out);
        let out_queue_bytes = Arc::clone(&self.out_queue_bytes);
        let busy = Arc::clone(&self.busy);
        let commit_out_queue_bytes = Arc::clone(&self.out_queue_bytes);
        let commit_busy = Arc::clone(&self.busy);
        let commit_io_accounting = Arc::clone(&self.io_accounting);
        let order = Arc::clone(&self.selected_write_order);
        let turn = PreparedSelectedPortWriteTurn::new();
        let busy_notify = Arc::clone(&self.busy_notify);
        let command_closed = Arc::clone(&self.command_closed);
        let profile_activity = self
            .profile_activity
            .as_ref()
            .map(|journal| {
                journal.reserve(self.id.clone(), Arc::clone(&self.profile_active_workers))
            })
            .transpose()
            .map_err(|()| SelectedPortWriteError::SystemLimit)?;
        let worker_profile_activity = profile_activity.clone();
        let (start, ready) = oneshot::channel::<SelectedPortWriteStart>();
        let wait_busy = Arc::clone(&busy);
        let wait_notify = Arc::clone(&busy_notify);
        let wait_queue = Arc::clone(&out_queue_bytes);
        // The part of a write that has reached the pipe. Like OTP's driver queue
        // it outlives a caller that dies while the write waits on a full pipe:
        // cancelling it would truncate the stream and strand the queue
        // accounting. Only the wait on a busy port stays cancellable, since a
        // command that was never queued is never sent.
        let write_to_pipe = move |turn: SelectedPortWriteStart,
                                  profile_activity: Option<
            Arc<dreamvm_resources::port_profile::PortActivityToken>,
        >| async move {
            let _profile_activity = profile_activity;
            let mut turn = turn.after_busy();
            turn.wait().await;
            let mut guard = stdin.lock().await;
            let result = match guard.as_mut() {
                None => PortWriteCompletion::Error,
                Some(stdin) => match stdin.write_all(&framed).await {
                    Ok(()) => match stdin.flush().await {
                        Ok(()) => {
                            bytes_out.fetch_add(payload_len as u64, Ordering::Relaxed);
                            PortWriteCompletion::Success
                        }
                        Err(_) => {
                            *guard = None;
                            PortWriteCompletion::Error
                        }
                    },
                    Err(_) => {
                        *guard = None;
                        PortWriteCompletion::Error
                    }
                },
            };
            let remaining = out_queue_bytes
                .fetch_sub(queued_len, Ordering::AcqRel)
                .saturating_sub(queued_len);
            if !limits.is_disabled()
                && remaining <= limits.low
                && busy.swap(false, Ordering::AcqRel)
            {
                busy_notify.notify_waiters();
            }
            result
        };
        let build = |completion| match completion {
            PortWriteCompletion::Success => dreamvm_error::resume::return_build(|builder| {
                let result = builder.atom(erly_symbols::Atom::known("true"))?;
                builder.select_result(result)
            }),
            PortWriteCompletion::Error => selected_port_command_badarg_recipe(),
        };
        let admission = if already_busy {
            // The wait for the port to drain is cancellable: a command that
            // was never queued is never sent. Only the write that follows is
            // handed to a task of its own.
            let policy = dreamvm_resources::native_trap::DetachPolicy::at_admission();
            dreamvm_resources::native_trap::trap_future_resume_host(
                async move {
                    // The admitted event slots remain owned until this worker
                    // either completes or is cancelled, including busy waiting.
                    let profile_activity = worker_profile_activity;
                    let Ok(turn) = ready.await else {
                        return PortWriteCompletion::Error;
                    };
                    loop {
                        let notified = wait_notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if command_closed.load(Ordering::Acquire) {
                            return PortWriteCompletion::Error;
                        }
                        if !wait_busy.load(Ordering::Acquire) {
                            break;
                        }
                        notified.await;
                    }
                    if command_closed.load(Ordering::Acquire) {
                        return PortWriteCompletion::Error;
                    }
                    let queued = wait_queue.fetch_add(queued_len, Ordering::AcqRel) + queued_len;
                    if !limits.is_disabled() && queued > limits.high {
                        wait_busy.store(true, Ordering::Release);
                    }
                    policy
                        .start(write_to_pipe(turn, profile_activity))
                        .await
                        .unwrap_or(PortWriteCompletion::Error)
                },
                || PortWriteCompletion::Error,
                build,
                selected_port_command_badarg_recipe,
            )
        } else {
            // The trap's own task is the committed write: it survives its
            // caller, and ends by itself if the command is never committed
            // (the start latch drops).
            dreamvm_resources::native_trap::trap_committed_future_resume_host(
                async move {
                    let Ok(turn) = ready.await else {
                        return PortWriteCompletion::Error;
                    };
                    write_to_pipe(turn, worker_profile_activity).await
                },
                || PortWriteCompletion::Error,
                build,
                selected_port_command_badarg_recipe,
            )
        }
        .map_err(SelectedPortWriteError::from)?;
        let future = match admission {
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future) => future,
            dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(_) => {
                unreachable!("a scheduler-attributed prepared write always traps")
            }
        };
        Ok(PreparedSelectedPortWrite {
            future: Some(future),
            start: Some(start),
            io_accounting: commit_io_accounting,
            out_queue_bytes: commit_out_queue_bytes,
            busy: commit_busy,
            limits,
            queued_len,
            payload_len,
            already_busy,
            order,
            turn,
            profile_activity,
        })
    }

    /// Write owned bytes while retaining an exact selected send return.
    #[cfg(test)]
    pub(crate) fn write_owned_return(
        &mut self,
        data: Vec<u8>,
        return_value: SelectedPortWriteReturn,
    ) -> Result<PortWrite, (SelectedPortWriteError, SelectedPortWriteReturn)> {
        let already_busy = self.read_busy_flag();
        self.write_owned_return_with_busy_snapshot(data, return_value, already_busy)
    }

    /// Write owned bytes while retaining a selected return under one busy read.
    pub(crate) fn write_owned_return_with_busy_snapshot(
        &mut self,
        data: Vec<u8>,
        return_value: SelectedPortWriteReturn,
        already_busy: bool,
    ) -> Result<PortWrite, (SelectedPortWriteError, SelectedPortWriteReturn)> {
        let payload_len = data.len();
        let framed = match frame_packet_output_owned_selected(self.packet, data) {
            Ok(framed) => framed,
            Err(error) => return Err((error, return_value)),
        };
        self.io_accounting.record_output(payload_len);
        let write = match self.write_framed(framed, payload_len, already_busy) {
            Ok(write) => write,
            Err(error) => return Err((error, return_value)),
        };
        let SelectedPortWriteOutcome::Command(admission) = write.outcome else {
            unreachable!("the host-only write cannot already retain a send return")
        };
        let outcome = match admission {
            dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(_completion) => {
                dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(return_value)
            }
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(completion) => {
                let future: dreamvm_error::TrapFuture = Box::pin(async move {
                    let _host_only = completion.await;
                    dreamvm_error::TrapCompletion::Resume(return_value.into_resume_recipe())
                });
                dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future)
            }
        };
        Ok(PortWrite {
            outcome: SelectedPortWriteOutcome::Return(outcome),
            suspended: write.suspended,
        })
    }

    /// The ONE busy-flag read that governs a single command.
    ///
    /// OTP's `erts_port_output` reads `prt->sched.flags` exactly once
    /// (`io.c:1753`) and answers `ERTS_PORT_OP_BUSY` from that one read
    /// (`io.c:1755-1758`) BEFORE `erts_ioq_iodata_vec_len` touches the command's
    /// iodata. Everything downstream -- the sender's suspend decision, the
    /// `system_monitor` `busy_port` record, and the enqueue -- must agree with
    /// that single value, so it is taken here, ahead of packet framing, and
    /// carried through rather than re-read.
    ///
    /// The flag is CLEARED from the write futures on the Tokio reactor, so two
    /// reads separated by real work can genuinely disagree; DREAM used to take
    /// one in `PortTable::write_data` for the monitor record and another in
    /// `Self::write_framed` for the park decision, with packet framing between
    /// them.
    fn read_busy_flag(&self) -> bool {
        !self.busy_limits.is_disabled() && self.busy.load(Ordering::Acquire)
    }

    fn write_framed(
        &mut self,
        framed: Vec<u8>,
        payload_len: usize,
        already_busy: bool,
    ) -> Result<PortWrite, PortWriteFailure> {
        let queued_len = framed.len() as u64;

        let order = Arc::clone(&self.selected_write_order);

        let mut admitted_turn =
            (!already_busy).then(|| PreparedSelectedPortWriteTurn::new().commit(&order));

        let deferred_turn = already_busy.then(PreparedSelectedPortWriteTurn::new);

        let limits = self.busy_limits;

        // Chunk 1/2 -- port output-queue enqueue with busy-port back-pressure.
        //
        // OTP splits `erts_port_command` two ways (`erl_bif_port.c:205-235`):
        //   (a) the port is NOT busy -> the command is accepted (enqueued) even
        //       if enqueuing pushes the queue past the high watermark; the
        //       SENDER is not suspended, but the port goes busy for the NEXT
        //       sender (`ERTS_PORT_OP_DONE` / `set_busy_port(1)`).
        //   (b) the port IS already busy -> `ERTS_PORT_OP_BUSY`: the sender
        //       suspends (`erts_suspend` on the port) and retries the command
        //       when the port drains (`ERTS_BIF_YIELD3`).
        //
        // Case (a) enqueues synchronously here so `queue_size` reflects the
        // accepted command immediately and the busy edge is set before the next
        // caller runs. Case (b) defers the enqueue into the future, which parks
        // on `busy_notify` until the queue drains below the low watermark.
        //
        // `already_busy` is the single `Self::read_busy_flag` value taken before
        // this command's iodata was framed; it is NOT re-read here.
        let admitted_queue = (!already_busy).then(|| {
            // Crossing the high watermark marks the port busy; the write
            // clears it on drain.
            QueuedBytes::enqueue(
                Arc::clone(&self.out_queue_bytes),
                Arc::clone(&self.busy),
                Arc::clone(&self.busy_notify),
                limits,
                queued_len,
            )
        });

        let stdin_arc = Arc::clone(&self.stdin);
        let bytes_out = Arc::clone(&self.bytes_out);
        let out_queue_bytes = Arc::clone(&self.out_queue_bytes);
        let busy = Arc::clone(&self.busy);
        let busy_notify = Arc::clone(&self.busy_notify);
        let command_closed = Arc::clone(&self.command_closed);
        let wait_busy = Arc::clone(&busy);
        let wait_notify = Arc::clone(&busy_notify);
        let wait_queue = Arc::clone(&out_queue_bytes);
        // The part of a write that has reached the pipe. Like OTP's driver queue
        // it outlives a caller that dies while the write waits on a full pipe:
        // cancelling it would truncate the stream and strand the queue
        // accounting. Only the wait on a busy port stays cancellable, since a
        // command that was never queued is never sent.
        let write_to_pipe = move |queued: QueuedBytes| async move {
            let mut turn = admitted_turn.take().unwrap_or_else(|| {
                deferred_turn
                    .expect("a busy selected command retains its turn")
                    .commit(&order)
            });

            turn.wait().await;
            let mut guard = stdin_arc.lock().await;
            let result = match guard.as_mut() {
                None => {
                    // Stdin was already closed (port closed or prior write error).
                    // Return the error atom; the caller raises `badarg`.
                    PortWriteCompletion::Error
                }
                Some(stdin) => match stdin.write_all(&framed).await {
                    Ok(()) => match stdin.flush().await {
                        Ok(()) => {
                            // Count only the command *payload* bytes, not the
                            // packet header. OTP increments `prt->bytes_out` by
                            // the command size in `erts_port_output` before
                            // `outputv` prepends the header (`io.c` lines
                            // 1402 / 1514).
                            //
                            // The explicit flush matters for the `{fd, 0, 1}`
                            // port over `tokio::io::stdout()`, which carries an
                            // internal buffer: without it a single quiet
                            // `port_command` (e.g. peer's `{started, node()}`
                            // handshake) can sit unflushed until the process
                            // exits or another write pushes it out, so a reader
                            // on the other end (the peer origin) blocks. For a
                            // spawned-child stdin pipe the flush is a no-op.
                            bytes_out.fetch_add(payload_len as u64, Ordering::Relaxed);
                            PortWriteCompletion::Success
                        }
                        Err(_) => {
                            *guard = None;
                            PortWriteCompletion::Error
                        }
                    },
                    Err(_) => {
                        // Broken pipe: clear the handle so subsequent writes
                        // immediately fail rather than hanging on a closed pipe.
                        *guard = None;
                        PortWriteCompletion::Error
                    }
                },
            };
            queued.release();

            drop(turn);
            result
        };
        let build = |completion| match completion {
            PortWriteCompletion::Success => dreamvm_error::resume::return_build(move |builder| {
                let result = builder.atom(erly_symbols::Atom::known("true"))?;
                builder.select_result(result)
            }),
            PortWriteCompletion::Error => selected_port_command_badarg_recipe(),
        };
        let admission = if already_busy {
            // The wait for the port to drain is cancellable: a command that
            // was never queued is never sent. Only the write that follows is
            // handed to a task of its own.
            let policy = dreamvm_resources::native_trap::DetachPolicy::at_admission();
            dreamvm_resources::native_trap::trap_future_resume_host(
                async move {
                    // Chunk 2 -- suspend the sender on a busy port. This is DREAM's
                    // analogue of OTP's `erts_suspend(BIF_P, .., prt)`: the process parks
                    // (as an async trap) until the port drains below the low watermark
                    // and `busy_notify` fires, then re-checks and enqueues its command.
                    // The `notified()` waiter is `enable()`d BEFORE the busy re-check so
                    // a drain landing in the gap between the check and the await is not
                    // lost (Tokio's documented race-free wait pattern).
                    loop {
                        let notified = wait_notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if command_closed.load(Ordering::Acquire) {
                            return PortWriteCompletion::Error;
                        }
                        if !wait_busy.load(Ordering::Acquire) {
                            break;
                        }
                        notified.await;
                    }
                    if command_closed.load(Ordering::Acquire) {
                        return PortWriteCompletion::Error;
                    }
                    // Un-busied: enqueue the retried command now (case (b) tail).
                    let queued = QueuedBytes::enqueue(
                        wait_queue,
                        wait_busy,
                        wait_notify,
                        limits,
                        queued_len,
                    );
                    policy
                        .start(write_to_pipe(queued))
                        .await
                        .unwrap_or(PortWriteCompletion::Error)
                },
                || PortWriteCompletion::Error,
                build,
                selected_port_command_badarg_recipe,
            )
        } else {
            // Already queued: the trap's own task is the committed write, so
            // it survives its caller without a task of its own.
            let queued = admitted_queue.expect("an unbusy command was queued at admission");
            dreamvm_resources::native_trap::trap_committed_future_resume_host(
                write_to_pipe(queued),
                || PortWriteCompletion::Error,
                build,
                selected_port_command_badarg_recipe,
            )
        }
        .map_err(SelectedPortWriteError::from)?;
        let outcome = SelectedPortWriteOutcome::Command(admission);

        Ok(PortWrite {
            outcome,
            suspended: already_busy,
        })
    }

    /// The port's live output-queue size in bytes (`port_info(P, queue_size)`).
    ///
    /// OTP: `erts_port_ioq_size`.
    pub fn queue_size(&self) -> u64 {
        self.out_queue_bytes.load(Ordering::Acquire)
    }

    /// `true` while the port is busy (output queue over the high watermark): a
    /// `port_command/2` sender will suspend until the queue drains below the
    /// low watermark.
    ///
    /// OTP: `ERTS_PTS_FLG_BUSY_PORT`.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Close the port-side data and command descriptors and mark the port as
    /// closed.
    ///
    /// Does not deliver the `{Port, closed}` mailbox message; that is the
    /// caller's responsibility after this function returns, using the port's
    /// `id` and `owner_pid`.
    ///
    /// Closing a port does not terminate its OS child. A reader task closes the
    /// data descriptor before the command descriptor and then waits for the
    /// child. A non-reading port hands its child to a detached waiter after
    /// closing the command descriptor. Blocking the scheduler thread here
    /// would freeze every other BEAM process while the OS reaps the child.
    pub fn close(&mut self, handle: &tokio::runtime::Handle) {
        self.trace_file.take();
        self.closed = true;
        self.command_closed.store(true, Ordering::Release);
        self.busy.store(false, Ordering::Release);
        self.busy_notify.notify_waiters();
        if let Some(close_tx) = self.close_tx.take() {
            let (data_closed_tx, data_closed_rx) = oneshot::channel();
            if close_tx.send(data_closed_tx).is_ok() {
                // The reader task owns the data descriptor. Once it confirms
                // that descriptor is gone, close the command descriptor. This
                // ordering prevents the child from racing command EOF while
                // data is still open.
                let stdin = Arc::clone(&self.stdin);
                handle.spawn(async move {
                    let _ = data_closed_rx.await;
                    let mut write = stdin.lock().await;
                    *write = None;
                });
                return;
            }
        }

        // There is no live reader task. Serialize command-descriptor closure
        // behind any in-flight writer, then reap the child when it chooses to
        // exit. Keeping both actions in one task ensures a contended mutex can
        // never leave the child waiting forever for command EOF.
        let stdin = Arc::clone(&self.stdin);
        let mut child = self.child.take();
        handle.spawn(async move {
            let mut write = stdin.lock().await;
            *write = None;
            drop(write);
            if let Some(child) = child.as_mut() {
                let _ = child.wait().await;
            }
        });
    }

    /// Close through the runtime that admitted this port.
    ///
    /// The final scheduler owner may be dropped without a currently entered
    /// runtime. The admitting handle remains the exact executor for the
    /// reader and writer tasks that own this port's descriptors.
    pub(crate) fn close_on_admitting_runtime(&mut self) {
        let handle = self.close_handle.clone();
        self.close(&handle);
    }

    /// Transfer port ownership to a new process (`{connect, Pid}` command).
    ///
    /// Updates `owner_pid` to `new_owner`. The caller is responsible for
    /// any notifications (OTP sends `{Port, connected}` to the old owner;
    /// that delivery is handled by the BIF caller, not here).
    ///
    /// OTP: `erlang:port_connect(Port, Pid)` and `erts_port_connect`.
    pub fn connect(&mut self, new_owner: DreamPid) {
        self.owner_pid = new_owner;
    }

    // Standalone tests consume the same framing owner without a table loan.
    #[cfg(test)]
    fn drain_messages(&mut self) -> Vec<PortMessage> {
        let mut out = Vec::new();
        while let Ok(message) = self.messages.try_recv() {
            if let PortMessage::ReadEpisode(mut episode) = message {
                episode
                    .bind_accounting(Arc::clone(&self.bytes_in), Arc::clone(&self.io_accounting));
                loop {
                    episode
                        .prepare(&mut self.read_framing)
                        .expect("prepare original read");
                    if let Some(message) = episode.output.pop() {
                        out.push(message);
                    }
                    if episode.complete {
                        break;
                    }
                }
                episode
                    .retire(true)
                    .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
            } else {
                out.push(message);
            }
        }
        out
    }

    /// Number of queued messages currently buffered on the receiver.
    pub fn pending_message_count(&self) -> usize {
        self.messages.len()
    }
}

fn selected_port_command_badarg_recipe() -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    dreamvm_error::resume::raise_build(dreamvm_error::Class::Error, |builder| {
        let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
        builder.select_result(reason)
    })
}

// ---------------------------------------------------------------------------
// Packet-mode stdin framing
// ---------------------------------------------------------------------------

/// Prepare selected packet framing before output accounting changes.
fn frame_packet_output_owned_selected(
    mode: PacketMode,
    mut payload: Vec<u8>,
) -> Result<Vec<u8>, SelectedPortWriteError> {
    frame_packet_output_in_place_selected(mode, &mut payload)?;
    Ok(payload)
}

/// Fallible in-place framing retains the exact unframed source on refusal.
fn frame_packet_output_in_place_selected(
    mode: PacketMode,
    payload: &mut Vec<u8>,
) -> Result<usize, SelectedPortWriteError> {
    let pb = match mode {
        PacketMode::Raw | PacketMode::Line(_) => return Ok(0),
        PacketMode::N1 => 1_usize,
        PacketMode::N2 => 2,
        PacketMode::N4 => 4,
    };
    let len = payload.len();
    let max = match pb {
        1 => 0xff,
        2 => 0xffff,
        _ => u32::MAX as usize,
    };
    if len > max {
        return Err(SelectedPortWriteError::Badarg);
    }
    payload
        .try_reserve_exact(pb)
        .map_err(|_| SelectedPortWriteError::SystemLimit)?;
    let be = (len as u32).to_be_bytes();
    payload.resize(len + pb, 0);
    payload.copy_within(..len, pb);
    payload[..pb].copy_from_slice(&be[4 - pb..]);
    Ok(pb)
}

// ---------------------------------------------------------------------------
// Packet-mode stdout reader
// ---------------------------------------------------------------------------

/// Read stdout from a port and dispatch `PortMessage::Data` frames per
/// `packet_mode`, sending each into `tx`.
///
/// Fires `notify.notify_one()` after each successful channel send so the
/// scheduler's idle-park path wakes immediately on new port data instead of
/// sleeping until the next timer deadline.
///
/// Returns `Some(deferred)` when stdout reaches EOF. Line mode defers its final
/// `noeol` units so the coordinator can place them after an optional exit
/// status and before EOF / port exit, matching OTP. Returns `None` if the
/// channel was closed before EOF.
///
/// OTP: `read_port` and `deliver_read_message`. The packet mode is applied
/// before delivery so each `{Port, {data, Bytes}}` message carries a single
/// framed unit.
// Keep the reader borrowed from its existing delivery and accounting owners.
#[allow(clippy::too_many_arguments)]
async fn read_stdout_framed<R: AsyncRead + Unpin>(
    mut stdout: R,
    _mode: PacketMode,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    _bytes_in: &AtomicU64,
    pending_messages: &AtomicUsize,
    _io_accounting: &IoAccounting,
    profile: Option<&PortReaderProfile>,
) -> Option<Vec<PortMessage>> {
    loop {
        let mut raw = vec![0u8; 4096];
        let read = stdout.read(&mut raw).await;
        let (activity, incident) = match profile {
            Some(profile) => {
                let token = profile
                    .journal
                    .reserve_reader(&profile.port, &profile.active_workers)
                    .await?;
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| token.activate()))
                        .err();
                (Some(token), incident)
            }
            None => (None, None),
        };
        match read {
            Ok(0) | Err(_) => {
                // The original coordinator drops stdout, obtains optional exit
                // status, then enqueues this EOF source before EOF/Exit. Home
                // flushes the sole framing state without a second tail owner.
                return Some(vec![completed_read(
                    Vec::new(),
                    true,
                    None,
                    activity,
                    incident,
                )]);
            }
            Ok(length) => {
                raw.truncate(length);
                if !publish_read_episode(tx, notify, pending_messages, raw, activity, incident)
                    .await
                {
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
async fn read_raw<R: AsyncRead + Unpin>(
    stdout: R,
    tx: &mpsc::Sender<PortMessage>,
    notify: &Notify,
    bytes_in: &AtomicU64,
    pending_messages: &AtomicUsize,
    io_accounting: &IoAccounting,
    profile: Option<&PortReaderProfile>,
) -> bool {
    read_stdout_framed(
        stdout,
        PacketMode::Raw,
        tx,
        notify,
        bytes_in,
        pending_messages,
        io_accounting,
        profile,
    )
    .await
    .is_some()
}

#[cfg(test)]
mod selected_profile_reader_tests {
    use super::*;
    use dreamvm_term::VmIdentityDomain;
    use dreamvm_trace::message::TraceTimestampSnapshot;

    #[test]
    fn queued_reader_teardown_cancels_rearm_during_hostile_incident_unwind() {
        struct HostilePayload(Arc<AtomicUsize>);

        impl Drop for HostilePayload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
                panic!("hostile caught-panic payload destructor");
            }
        }

        let domain = VmIdentityDomain::new();
        let port = domain.mint_port(1).expect("local port");
        let journal = crate::profile_activity::PortProfileJournal::new(Arc::new(Notify::new()));
        let observer_attempts = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&observer_attempts);
        journal.bind_timestamp(Arc::new(move || {
            Some((
                observed.fetch_add(1, Ordering::SeqCst) as u64,
                TraceTimestampSnapshot::None,
            ))
        }));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let activity = journal
            .reserve(port, Arc::clone(&active_workers))
            .expect("admit original reader observer");
        let _ = activity.activate();
        let hostile_drops = Arc::new(AtomicUsize::new(0));
        let (rearm, mut rearmed) = oneshot::channel();
        let episode = completed_read(
            b"unconsumed".to_vec(),
            false,
            Some(rearm),
            Some(activity),
            Some(Box::new(HostilePayload(Arc::clone(&hostile_drops)))),
        );

        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let (tx, _receiver) = mpsc::channel(1);
            tx.try_send(episode)
                .expect("queue the original reader episode");
            // Receiver destruction owns the queued episode during this unwind.
            panic!("original receiver teardown");
        }));
        assert_eq!(
            unwind
                .expect_err("preserve the original unwind")
                .downcast_ref::<&str>(),
            Some(&"original receiver teardown")
        );
        assert_eq!(hostile_drops.load(Ordering::SeqCst), 1);
        assert_eq!(observer_attempts.load(Ordering::SeqCst), 2);
        assert_eq!(active_workers.load(Ordering::SeqCst), 0);
        assert_eq!(
            rearmed.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
    }

    #[tokio::test]
    async fn selected_raw_reader_records_data_before_owner_delivery() {
        let domain = VmIdentityDomain::new();
        let port = domain.mint_port(1).expect("local port");
        let notify = Arc::new(Notify::new());
        let journal = crate::profile_activity::PortProfileJournal::new(Arc::clone(&notify));
        let sequence = Arc::new(AtomicU64::new(0));
        journal.bind_timestamp(Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                TraceTimestampSnapshot::None,
            ))
        }));
        let profile = PortReaderProfile {
            journal: Arc::clone(&journal),
            port: port.clone(),
            active_workers: Arc::new(AtomicUsize::new(0)),
        };
        let (mut writer, reader) = tokio::io::duplex(16);
        let (tx, mut rx) = mpsc::channel(4);
        let bytes_in = Arc::new(AtomicU64::new(0));
        let pending = AtomicUsize::new(0);
        let io = Arc::new(IoAccounting::new());
        let read = read_raw(
            reader,
            &tx,
            &notify,
            &bytes_in,
            &pending,
            &io,
            Some(&profile),
        );
        let write = async move {
            writer.write_all(b"x").await.expect("write one byte");
            drop(writer);
        };
        let consume = async {
            let Some(PortMessage::ReadEpisode(mut original)) = rx.recv().await else {
                panic!("the original read crosses only its existing channel");
            };
            assert_eq!(
                bytes_in.load(Ordering::Relaxed),
                0,
                "channel acceptance is not callback accounting"
            );
            original.bind_accounting(Arc::clone(&bytes_in), Arc::clone(&io));
            let mut framing = crate::read_framing::OsReadFraming::new(PacketMode::Raw);
            original
                .prepare(&mut framing)
                .expect("original callback admission");
            assert!(matches!(original.current(), PortMessage::Data(data) if data == b"x"));
            assert_eq!(bytes_in.load(Ordering::Relaxed), 1);
            original.advance();
            original
                .retire(true)
                .expect("offloan completion permits original rearm");
        };
        let (complete, (), ()) = tokio::join!(read, write, consume);
        assert!(complete);
        assert!(
            journal
                .front()
                .is_some_and(|edge| edge.port == port && edge.active)
        );
        journal.pop();
        assert!(
            journal
                .front()
                .is_some_and(|edge| edge.port == port && !edge.active)
        );
    }
}

fn note_message_pending(pending_messages: &AtomicUsize, notify: &Notify) {
    pending_messages.fetch_add(1, Ordering::Relaxed);
    notify.notify_one();
}

fn port_exit_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }

    -1
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Bytes one accepted command holds in the port's output queue.
///
/// The bytes come back exactly once: on [`Self::release`] after the write
/// settles, or on drop if the write never runs (a refused trap admission, a
/// runtime shutdown). Without that a lost command would leave the queue
/// counted and the port busy forever, parking every later sender.
struct QueuedBytes {
    queue: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    notify: Arc<Notify>,
    limits: BusyLimits,
    len: u64,
    returned: bool,
}

impl QueuedBytes {
    /// Enqueue `len` bytes; crossing the high watermark marks the port busy
    /// for the next sender (`set_busy_port(1)`, `io.c:5199`).
    fn enqueue(
        queue: Arc<AtomicU64>,
        busy: Arc<AtomicBool>,
        notify: Arc<Notify>,
        limits: BusyLimits,
        len: u64,
    ) -> Self {
        let queued = queue.fetch_add(len, Ordering::AcqRel) + len;
        if !limits.is_disabled() && queued > limits.high {
            busy.store(true, Ordering::Release);
        }
        Self {
            queue,
            busy,
            notify,
            limits,
            len,
            returned: false,
        }
    }

    /// Return the bytes once the write has flushed (or failed: OTP drops a
    /// failed command's bytes rather than leaving them queued). Draining to
    /// `<= low` clears the busy flag (`set_busy_port(0)` +
    /// `erts_port_resume_procs`, `io.c:5230-5252`) and wakes any sender parked
    /// on the busy port, but only on the busy -> non-busy edge (`swap`
    /// returning the previous `true`), so the resume fires once per drain.
    fn release(mut self) {
        self.return_bytes();
    }

    fn return_bytes(&mut self) {
        if std::mem::replace(&mut self.returned, true) {
            return;
        }
        let remaining = self
            .queue
            .fetch_sub(self.len, Ordering::AcqRel)
            .saturating_sub(self.len);
        if !self.limits.is_disabled()
            && remaining <= self.limits.low
            && self.busy.swap(false, Ordering::AcqRel)
        {
            self.notify.notify_waiters();
        }
    }
}

impl Drop for QueuedBytes {
    fn drop(&mut self) {
        self.return_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::frame_packet_output_owned_selected as frame_packet_output_owned;

    fn frame_packet_output(
        mode: PacketMode,
        payload: &[u8],
    ) -> Result<Vec<u8>, SelectedPortWriteError> {
        frame_packet_output_owned_selected(mode, payload.to_vec())
    }

    fn local_handle() -> tokio::runtime::Handle {
        // Create a single-threaded runtime for tests.
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
        rt.handle().clone()
    }

    /// Poll for the port's first `Data` message. A fixed sleep before a single
    /// drain flakes whenever the host is busy enough to delay the child.
    fn first_data(port: &mut Port, handle: &tokio::runtime::Handle) -> Option<Vec<u8>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let data = port.drain_messages().into_iter().find_map(|message| {
                if let PortMessage::Data(bytes) = message {
                    Some(bytes)
                } else {
                    None
                }
            });
            if data.is_some() || std::time::Instant::now() >= deadline {
                return data;
            }
            handle
                .block_on(async { tokio::time::sleep(std::time::Duration::from_millis(5)).await });
        }
    }

    fn test_domain() -> dreamvm_term::VmIdentityDomain {
        use std::sync::OnceLock;
        static DOMAIN: OnceLock<dreamvm_term::VmIdentityDomain> = OnceLock::new();
        DOMAIN
            .get_or_init(dreamvm_term::VmIdentityDomain::new)
            .clone()
    }

    fn make_port_id(n: u64) -> DreamPort {
        test_domain().mint_port(n).expect("valid test port")
    }

    fn test_owner() -> DreamPid {
        test_domain().mint_pid(1, 0).expect("valid test pid")
    }

    fn raw_config(program: &str, args: Vec<String>) -> PortConfig {
        PortConfig {
            program: program.to_string(),
            args,
            binary_mode: true,
            ..Default::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_output_error_retires_descriptor_and_keeps_one_terminal() {
        let path =
            std::env::temp_dir().join(format!("dream-file-output-error-{}", std::process::id()));
        std::fs::write(&path, []).expect("real regular file");
        let signals = PortDeliverySignals::isolated(Arc::new(Notify::new()));
        let mut port = Port::open_trace_file(
            path.to_str().unwrap(),
            &PortConfig::default(),
            make_port_id(999),
            test_owner(),
            &local_handle(),
            signals.clone(),
        )
        .unwrap();
        // Use an actual read-only descriptor to exercise the OS failure path,
        // without an injected errno, driver mock or another writer owner.
        port.trace_file.as_mut().unwrap().0 =
            crate::file_tracer::FileTracer::read_only_for_test(&path);
        port.write_file_trace(&[131, 97, 1]);
        assert!(!port.file_tracer_is_live());
        port.write_file_trace(&[131, 97, 2]);
        assert_eq!(signals.pending_messages.load(Ordering::Acquire), 1);
        let messages = port.drain_messages();
        assert!(matches!(
            messages.as_slice(),
            [PortMessage::DriverExit("ebadf")]
        ));
        assert_eq!(port.pending_message_count(), 0);
        assert!(std::fs::read(&path).unwrap().is_empty());
        port.close_on_admitting_runtime();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn spawn_echo_and_drain_data() {
        let handle = local_handle();
        let cfg = raw_config("/bin/echo", vec!["hello".to_string()]);
        let id = make_port_id(1);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/echo must succeed");

        let first_data = first_data(&mut port, &handle);
        assert_eq!(
            first_data.as_deref(),
            Some(b"hello\n".as_slice()),
            "/bin/echo hello must output 'hello\\n'"
        );

        port.close(&handle);
    }

    #[test]
    fn spawn_cat_write_and_read_back() {
        let handle = local_handle();
        let cfg = raw_config("/bin/cat", vec![]);
        let id = make_port_id(2);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/cat must succeed");

        // Write a line to cat's stdin.  `trap_io` falls back to `block_on`
        // when no scheduler slot is active.  Enter the runtime context so
        // `Handle::try_current()` inside `trap_io` succeeds.
        let result = {
            let _guard = handle.enter();
            port.write(b"ping\n")
        };
        result.expect("write must succeed");

        let data = first_data(&mut port, &handle);
        assert_eq!(
            data.as_deref(),
            Some(b"ping\n".as_slice()),
            "/bin/cat must echo stdin to stdout"
        );

        port.close(&handle);
    }

    #[cfg(unix)]
    #[test]
    fn spawn_executable_honours_explicit_arg0() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'arg0=%s' \"$0\"".to_string()],
            arg0: Some("dream-argv-zero".to_string()),
            binary_mode: true,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(3),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn /bin/sh with explicit arg0");

        let data = first_data(&mut port, &handle);
        assert_eq!(data.as_deref(), Some(b"arg0=dream-argv-zero".as_slice()));
        port.close(&handle);
    }

    #[cfg(unix)]
    #[test]
    fn nouse_stdio_maps_port_pipes_to_descriptors_three_and_four() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "IFS= read -r value <&3; printf 'fd4=%s' \"$value\" >&4".to_string(),
            ],
            binary_mode: true,
            spawn_io: SpawnIo::FileDescriptors3And4,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(4),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn /bin/sh with nouse_stdio descriptors");

        {
            let _guard = handle.enter();
            port.write(b"from-port\n")
                .expect("write command through fd 3");
        }
        let data = first_data(&mut port, &handle);
        assert_eq!(data.as_deref(), Some(b"fd4=from-port".as_slice()));
        port.close(&handle);
    }

    #[test]
    fn close_marks_port_closed() {
        let handle = local_handle();
        let cfg = raw_config("/bin/cat", vec![]);
        let id = make_port_id(3);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/cat must succeed");
        assert!(!port.closed);
        port.close(&handle);
        assert!(port.closed);
    }

    #[cfg(unix)]
    #[test]
    fn non_reader_close_releases_command_pipe_after_writer_unlocks() {
        let handle = local_handle();
        let marker = std::env::temp_dir().join(format!(
            "dreamvm-port-contended-close-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "read _ || :; printf closed > \"$DREAM_PORT_CLOSE_MARKER\"".to_string(),
            ],
            env: vec![(
                "DREAM_PORT_CLOSE_MARKER".to_string(),
                Some(marker.to_string_lossy().into_owned()),
            )],
            binary_mode: true,
            direction: Direction::WriteOnly,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(30),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn write-only child");

        let stdin = Arc::clone(&port.stdin);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = oneshot::channel();
        handle.spawn(async move {
            let _write = stdin.lock().await;
            locked_tx.send(()).expect("report held write lock");
            let _ = release_rx.await;
        });
        locked_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("test writer acquired the command-pipe lock");

        port.close(&handle);
        release_tx.send(()).expect("release test writer");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !marker.is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "close left the child waiting for command EOF after an in-flight writer released"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read_to_string(&marker).expect("read child marker"),
            "closed"
        );
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn exit_status_emitted_when_option_set() {
        // /bin/true exits with status 0; /bin/false exits with status 1.
        // Verify that ExitStatus(0) arrives when exit_status: true.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            binary_mode: true,
            exit_status: true,
            ..Default::default()
        };
        let id = make_port_id(4);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        // Give the reader task time to reap the child and emit ExitStatus.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let exit_msg = msgs.iter().find_map(|m| {
            if let PortMessage::ExitStatus(code) = m {
                Some(*code)
            } else {
                None
            }
        });
        assert!(
            exit_msg.is_some(),
            "/bin/true with exit_status:true must deliver ExitStatus message"
        );
        assert_eq!(exit_msg.unwrap(), 0, "/bin/true must exit with status 0");
    }

    /// Verify that `PortConfig::default()` matches the BEAM-documented
    /// defaults: no `cd`, byte-stream mode (`binary_mode: false`), `eof:
    /// false`, `exit_status: false`, `PacketMode::Raw`, empty env, and
    /// `stderr_to_stdout: false`.
    ///
    /// This test exists to catch regressions if a new field's default is
    /// set incorrectly -- a silent wrong default here would silently change
    /// port behaviour for every call site that uses struct-update syntax.
    #[test]
    fn port_config_default_matches_beam_defaults() {
        let cfg = PortConfig::default();
        assert_eq!(cfg.program, "", "default program must be empty string");
        assert!(cfg.args.is_empty(), "default args must be empty");
        assert!(
            cfg.arg0.is_none(),
            "default arg0 must use the executable path"
        );
        assert!(cfg.cd.is_none(), "default cd must be None (inherit cwd)");
        assert!(!cfg.binary_mode, "default binary_mode must be false");
        assert!(!cfg.eof, "default eof must be false");
        assert!(!cfg.exit_status, "default exit_status must be false");
        assert_eq!(
            cfg.packet,
            PacketMode::Raw,
            "default packet mode must be Raw (no framing)"
        );
        assert!(cfg.env.is_empty(), "default env overrides must be empty");
        assert!(
            !cfg.stderr_to_stdout,
            "default stderr_to_stdout must be false"
        );
        assert_eq!(cfg.spawn_io, SpawnIo::Stdio, "stdio is the OTP default");
    }

    #[test]
    fn stderr_to_stdout_merges_child_stderr_into_data_stream() {
        // OTP's `stderr_to_stdout` option routes the child's stderr into the
        // same stream the owner receives as port data.  Validated against OTP
        // 29.0.5: `open_port({spawn, "echo err 1>&2"}, [stderr_to_stdout])`
        // delivers `{P, {data, <<"err\n">>}}`.
        //
        // OTP: `erts/preloaded/src/erlang.erl` `stderr_to_stdout` option.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "echo err 1>&2".to_string()],
            binary_mode: true,
            stderr_to_stdout: true,
            ..Default::default()
        };
        let id = make_port_id(6);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let merged: Vec<u8> = msgs
            .iter()
            .filter_map(|m| {
                if let PortMessage::Data(b) = m {
                    Some(b.clone())
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        assert_eq!(
            merged, b"err\n",
            "stderr_to_stdout must merge child stderr into the port data stream"
        );

        port.close(&handle);
    }

    #[cfg(unix)]
    #[test]
    fn stderr_to_stdout_uses_one_ordered_line_framer() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "printf 'stdout\\n'; printf 'stderr\\n' >&2".to_string(),
            ],
            binary_mode: true,
            packet: PacketMode::Line(80),
            stderr_to_stdout: true,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(7),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn merged line-mode child");

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        let mut lines = Vec::new();
        while std::time::Instant::now() < deadline && lines.len() < 2 {
            lines.extend(
                port.drain_messages()
                    .into_iter()
                    .filter_map(|message| match message {
                        PortMessage::LineData { bytes, eol } => Some((bytes, eol)),
                        _ => None,
                    }),
            );
            if lines.len() < 2 {
                handle.block_on(async {
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await
                });
            }
        }
        assert_eq!(
            lines,
            vec![(b"stdout".to_vec(), true), (b"stderr".to_vec(), true)],
            "stdout and stderr must share one ordered framing stream"
        );
        port.close(&handle);
    }

    #[cfg(unix)]
    #[test]
    fn stderr_to_stdout_uses_one_packet_framer_across_both_descriptors() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "printf '\\000\\005he'; printf 'llo' >&2".to_string(),
            ],
            binary_mode: true,
            packet: PacketMode::N2,
            stderr_to_stdout: true,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(70),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn merged packet-mode child");

        let messages = drain_until_quiet(&mut port, &handle);
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, PortMessage::Data(bytes) if bytes == b"hello")),
            "one packet split across stdout and stderr must be framed once, got {messages:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn no_exit_status_without_option() {
        // Without exit_status: true, no ExitStatus message is emitted.
        let handle = local_handle();
        let cfg = raw_config("/bin/true", vec![]);
        let id = make_port_id(5);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        let has_exit = msgs.iter().any(|m| matches!(m, PortMessage::ExitStatus(_)));
        assert!(
            !has_exit,
            "without exit_status option, no ExitStatus message must be emitted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn signalled_child_reports_shell_style_exit_status() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "kill -TERM $$".to_string()],
            binary_mode: true,
            eof: true,
            exit_status: true,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(71),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn signalled child");

        let messages = drain_until_quiet(&mut port, &handle);
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, PortMessage::ExitStatus(143))),
            "SIGTERM must be reported as 128 + 15, got {messages:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn natural_eof_emits_port_exit_normal_without_options() {
        // No `eof`, no `exit_status`: a clean child EOF emits a single
        // `PortMessage::Exit` -- the normal port-exit signal the scheduler
        // delivers to the owner. OTP: `driver_failure_eof` ->
        // `erts_deliver_port_exit(prt, id, am_normal, 0, 0)`.
        let handle = local_handle();
        let cfg = raw_config("/bin/true", vec![]);
        let id = make_port_id(7);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::Exit)),
            "natural EOF without options must emit the normal Exit marker, got {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, PortMessage::Eof)),
            "no `eof` option => no {{Port, eof}} message"
        );
    }

    #[test]
    fn eof_option_suppresses_port_exit_signal() {
        // With the `eof` (soft-eof) option, EOF delivers `{Port, eof}` and the
        // port-exit signal is suppressed. OTP: `driver_failure_term` with the
        // `SOFT_EOF` state flag delivers `am_eof` and does *not* call
        // `erts_deliver_port_exit`.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            binary_mode: true,
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(8);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::Eof)),
            "`eof` option must deliver {{Port, eof}}, got {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, PortMessage::Exit)),
            "`eof` option must suppress the port-exit signal, got {msgs:?}"
        );
    }

    /// Drain a port until a terminal condition, sleeping in short bursts so the
    /// reader task has time to produce output without a fixed long sleep.
    /// Returns every message drained.
    fn drain_until_quiet(port: &mut Port, handle: &tokio::runtime::Handle) -> Vec<PortMessage> {
        let mut all = Vec::new();
        // Up to ~1s total in 50ms bursts; stop early once we have seen an exit
        // or two consecutive empty drains after receiving data.
        let mut empty_streak = 0;
        for _ in 0..20 {
            handle
                .block_on(async { tokio::time::sleep(std::time::Duration::from_millis(50)).await });
            let batch = port.drain_messages();
            if batch.is_empty() {
                empty_streak += 1;
                if !all.is_empty() && empty_streak >= 2 {
                    break;
                }
            } else {
                empty_streak = 0;
                let saw_exit = batch
                    .iter()
                    .any(|m| matches!(m, PortMessage::Exit | PortMessage::Eof));
                all.extend(batch);
                if saw_exit {
                    break;
                }
            }
        }
        all
    }

    fn line_units(msgs: &[PortMessage]) -> Vec<(Vec<u8>, bool)> {
        msgs.iter()
            .filter_map(|m| {
                if let PortMessage::LineData { bytes, eol } = m {
                    Some((bytes.clone(), *eol))
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn line_mode_wraps_complete_line_as_eol() {
        // OTP 29.0.5: open_port({spawn, "printf 'hello\\n'"}, [{line,80},binary])
        // delivers {P, {data, {eol, <<"hello">>}}}.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'hello\\nwo'".to_string()],
            binary_mode: true,
            packet: PacketMode::Line(80),
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(20);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        let msgs = drain_until_quiet(&mut port, &handle);
        let units = line_units(&msgs);
        // Complete line "hello" => eol; trailing partial "wo" => noeol at EOF.
        assert_eq!(
            units,
            vec![(b"hello".to_vec(), true), (b"wo".to_vec(), false)],
            "line mode must wrap data as eol/noeol, got {msgs:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn line_mode_input_accounting_counts_raw_delimiters() {
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'a\\nb\\n'".to_string()],
            binary_mode: true,
            packet: PacketMode::Line(80),
            eof: true,
            ..Default::default()
        };
        let mut port = Port::spawn(
            &cfg,
            make_port_id(72),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        )
        .expect("spawn line-accounting child");

        let messages = drain_until_quiet(&mut port, &handle);
        assert_eq!(line_units(&messages).len(), 2, "expected two lines");
        assert_eq!(
            port.bytes_in.load(Ordering::Relaxed),
            4,
            "port input counts the two newline delimiters stripped from delivery"
        );
        port.close(&handle);
    }

    #[test]
    fn line_mode_splits_overlong_line_into_noeol_chunks() {
        // OTP 29.0.5: open_port({spawn, "printf 'abcdefXY\\nZ'"}, [{line,3},...])
        // delivers [{noeol,<<"abc">>},{noeol,<<"def">>},{eol,<<"XY">>}] then the
        // trailing "Z" as {noeol,<<"Z">>} at EOF.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'abcdefXY\\nZ'".to_string()],
            binary_mode: true,
            packet: PacketMode::Line(3),
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(21);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        let msgs = drain_until_quiet(&mut port, &handle);
        let units = line_units(&msgs);
        assert_eq!(
            units,
            vec![
                (b"abc".to_vec(), false),
                (b"def".to_vec(), false),
                (b"XY".to_vec(), true),
                (b"Z".to_vec(), false),
            ],
            "over-long line must split into noeol chunks of L bytes, got {msgs:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn line_mode_exact_newline_end_emits_no_trailing_unit() {
        // A stream ending exactly on a newline produces a single eol unit and
        // nothing further (no spurious empty noeol). OTP does the same.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'one\\n'".to_string()],
            binary_mode: true,
            packet: PacketMode::Line(80),
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(22);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        let msgs = drain_until_quiet(&mut port, &handle);
        let units = line_units(&msgs);
        assert_eq!(
            units,
            vec![(b"one".to_vec(), true)],
            "exact-newline end must emit one eol unit and nothing more, got {msgs:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn frame_packet_output_prepends_be_length_header() {
        // OTP `outputv` prepends a `pb`-byte big-endian length header.
        // Verified against OTP 29.0.5: a {packet,2} `port_command(P, <<"hi">>)`
        // puts `00 02 68 69` on the child's stdin (captured via `od`).
        // OTP: `erts/emulator/sys/unix/sys_drivers.c` line 1055.
        assert_eq!(
            frame_packet_output(PacketMode::N2, b"hi").unwrap(),
            vec![0x00, 0x02, b'h', b'i'],
            "packet-2 must prepend a 2-byte BE length"
        );
        assert_eq!(
            frame_packet_output(PacketMode::N1, b"hi").unwrap(),
            vec![0x02, b'h', b'i'],
            "packet-1 must prepend a 1-byte length"
        );
        assert_eq!(
            frame_packet_output(PacketMode::N4, b"hi").unwrap(),
            vec![0x00, 0x00, 0x00, 0x02, b'h', b'i'],
            "packet-4 must prepend a 4-byte BE length"
        );
        // Raw and Line modes write the payload unframed.
        assert_eq!(frame_packet_output(PacketMode::Raw, b"hi").unwrap(), b"hi");
        assert_eq!(
            frame_packet_output(PacketMode::Line(80), b"hi").unwrap(),
            b"hi"
        );
    }

    #[test]
    fn owned_packet_framing_reuses_the_payload_allocation() {
        let mut raw = Vec::with_capacity(8);
        raw.extend_from_slice(b"hi");
        let raw_ptr = raw.as_ptr();
        let raw = frame_packet_output_owned(PacketMode::Raw, raw).unwrap();
        assert_eq!(raw.as_ptr(), raw_ptr);

        let mut packet = Vec::with_capacity(8);
        packet.extend_from_slice(b"hi");
        let packet_ptr = packet.as_ptr();
        let packet = frame_packet_output_owned(PacketMode::N2, packet).unwrap();
        assert_eq!(packet.as_ptr(), packet_ptr);
        assert_eq!(packet, [0x00, 0x02, b'h', b'i']);
    }

    #[test]
    fn frame_packet_output_rejects_overflow() {
        // packet-1 caps at 255 bytes, packet-2 at 65535. Over-cap payloads are
        // EINVAL in OTP (the port fails); DREAM surfaces badarg.
        // OTP: `erts/emulator/sys/unix/sys_drivers.c` line 1069.
        let big1 = vec![0u8; 256];
        assert!(
            frame_packet_output(PacketMode::N1, &big1).is_err(),
            "packet-1 payload > 255 bytes must be rejected"
        );
        let exactly255 = vec![0u8; 255];
        assert!(
            frame_packet_output(PacketMode::N1, &exactly255).is_ok(),
            "packet-1 payload of exactly 255 bytes is valid"
        );
        let big2 = vec![0u8; 0x1_0000];
        assert!(
            frame_packet_output(PacketMode::N2, &big2).is_err(),
            "packet-2 payload > 65535 bytes must be rejected"
        );
    }

    #[test]
    fn port_command_packet2_frames_wire_bytes_end_to_end() {
        // Full path: a {packet,2} port_command must put `00 02 68 69` on the
        // child's actual stdin. Capture the wire bytes by piping stdin to a
        // temp file via `sh -c 'cat > FILE'`.
        let handle = local_handle();
        let dir = std::env::temp_dir();
        let path = dir.join(format!("dream_pkt2_wire_{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), format!("cat > {}", path.display())],
            binary_mode: true,
            packet: PacketMode::N2,
            ..Default::default()
        };
        let id = make_port_id(30);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        {
            let _guard = handle.enter();
            port.write(b"hi").expect("packet-2 write must succeed");
        }
        // Close stdin so `cat` sees EOF and flushes the file.
        port.close(&handle);
        // Give the child time to flush + exit.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let wire = std::fs::read(&path).expect("capture file must exist");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            wire,
            vec![0x00, 0x02, b'h', b'i'],
            "packet-2 wire bytes must be the 2-byte BE header + payload"
        );
    }

    #[test]
    fn line_mode_strips_crlf_but_keeps_lone_cr() {
        // OTP 29.0.5: line mode drops the CR in a CRLF (only `\n` is the
        // delimiter) but keeps a lone CR not followed by `\n`.
        //   printf 'a\r\nx\ry\n' => [{eol,<<"a">>}, {eol,<<"x\ry">>}].
        // OTP: `erts/emulator/beam/io.c` `read_linebuf` CR-hold states.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'a\\r\\nx\\ry\\n'".to_string()],
            binary_mode: true,
            packet: PacketMode::Line(80),
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(32);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        let msgs = drain_until_quiet(&mut port, &handle);
        let units = line_units(&msgs);
        assert_eq!(
            units,
            vec![(b"a".to_vec(), true), (b"x\ry".to_vec(), true)],
            "CRLF must drop the CR; a lone CR must be kept, got {msgs:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn packet2_round_trip_through_cat() {
        // Bidirectional packet-2: writing <<"hello">> through a {packet,2} port
        // backed by `cat` (which echoes the framed bytes verbatim) must deliver
        // back exactly <<"hello">> -- the write framer and read deframer agree.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/cat".to_string(),
            binary_mode: true,
            packet: PacketMode::N2,
            ..Default::default()
        };
        let id = make_port_id(31);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/cat must succeed");

        {
            let _guard = handle.enter();
            port.write(b"hello").expect("packet-2 write must succeed");
        }
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let msgs = port.drain_messages();
        let data = msgs.iter().find_map(|m| {
            if let PortMessage::Data(b) = m {
                Some(b.clone())
            } else {
                None
            }
        });
        assert_eq!(
            data.expect("cat must echo the framed packet back"),
            b"hello",
            "packet-2 round-trip must strip the header and recover the payload"
        );
        port.close(&handle);
    }

    #[test]
    fn line_mode_exact_length_then_newline_is_eol_not_noeol() {
        // A line of exactly `L` bytes terminated by a newline is a single
        // `{eol, Line}`, NOT `{noeol, Line}` + `{eol, <<>>}`. OTP checks for the
        // newline at the top of `read_linebuf` before the FULL->NOEOL transition,
        // so the cap-length split lands one byte late.
        //
        // OTP 29.0.5: open_port({spawn,"printf 'abc\\ndef\\n'"}, [{line,3},...])
        // => [{eol,<<"abc">>}, {eol,<<"def">>}].
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf 'abc\\ndef\\n'".to_string()],
            binary_mode: true,
            packet: PacketMode::Line(3),
            eof: true,
            ..Default::default()
        };
        let id = make_port_id(23);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/sh must succeed");

        let msgs = drain_until_quiet(&mut port, &handle);
        let units = line_units(&msgs);
        assert_eq!(
            units,
            vec![(b"abc".to_vec(), true), (b"def".to_vec(), true)],
            "exact-length line + newline must be eol, not a noeol split, got {msgs:?}"
        );
        port.close(&handle);
    }

    #[test]
    fn exit_status_still_followed_by_port_exit_signal() {
        // With `exit_status` but no `eof`: OTP delivers `{Port, {exit_status,
        // N}}` AND then the `{'EXIT', Port, normal}` signal. The status message
        // does not replace the exit signal. Probed against OTP 29.0.5.
        let handle = local_handle();
        let cfg = PortConfig {
            program: "/bin/true".to_string(),
            binary_mode: true,
            exit_status: true,
            ..Default::default()
        };
        let id = make_port_id(9);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/true must succeed");

        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let msgs = port.drain_messages();
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::ExitStatus(0))),
            "exit_status:true must deliver ExitStatus(0), got {msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::Exit)),
            "exit_status does not replace the port-exit signal, got {msgs:?}"
        );
        // Ordering: the status message precedes the exit signal.
        let status_pos = msgs
            .iter()
            .position(|m| matches!(m, PortMessage::ExitStatus(_)));
        let exit_pos = msgs.iter().position(|m| matches!(m, PortMessage::Exit));
        assert!(
            status_pos < exit_pos,
            "{{Port,{{exit_status,N}}}} must precede the exit signal, got {msgs:?}"
        );
    }

    // Prefill the genuine pipe before admitting its reader. The first completed
    // read owns all bytes, independent of concurrent writer timing.
    #[cfg(unix)]
    #[test]
    fn fd_read_episode_retains_two_line_outputs_until_rearm() {
        use tokio::net::unix::pipe;

        let handle = local_handle();
        let _enter = handle.enter();
        let (mut feed, read) = pipe::pipe().expect("original input pipe");
        let (write, _output) = pipe::pipe().expect("original output pipe");
        handle.block_on(async {
            feed.write_all(b"flat\n").await.expect("prefill one input");
        });
        let io = Arc::new(IoAccounting::new());
        let mut port = Port::open_fd_streams_with_io_accounting(
            read,
            Box::new(write),
            &PortConfig {
                binary_mode: true,
                eof: true,
                packet: PacketMode::Line(2),
                ..Default::default()
            },
            make_port_id(51),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
            Arc::clone(&io),
        );
        handle.block_on(async {
            let message = tokio::time::timeout(std::time::Duration::from_secs(1), port.messages.recv())
                .await.expect("original completed pipe read").expect("reader source");
            let PortMessage::ReadEpisode(mut original) = message else {
                panic!("the original reader transfers its byte owner");
            };
            assert_eq!(original.raw, b"flat\n");
            let raw_owner = original.raw.as_ptr();
            assert_eq!(port.bytes_in.load(Ordering::Relaxed), 0);
            original.bind_accounting(Arc::clone(&port.bytes_in), Arc::clone(&io));
            // A second actual input cannot be read until this source retires.
            feed.write_all(b"next\n").await.expect("queue next input");
            original.prepare(&mut port.read_framing).expect("first framing admission");
            assert!(matches!(original.current(), PortMessage::LineData { bytes, eol: false } if bytes == b"fl"));
            assert_eq!(original.raw.as_ptr(), raw_owner);
            assert!(original.advance());
            original.prepare(&mut port.read_framing).expect("second framing admission");
            assert!(matches!(original.current(), PortMessage::LineData { bytes, eol: true } if bytes == b"at"));
            assert_eq!(original.raw.as_ptr(), raw_owner);
            assert_eq!(io.totals(), (5, 0), "account the completed read once");
            assert!(!original.advance());
            assert!(matches!(port.messages.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            original.retire(true).unwrap_or_else(|incident| std::panic::resume_unwind(incident));
            let next = tokio::time::timeout(std::time::Duration::from_secs(1), port.messages.recv())
                .await.expect("completion rearms original reader").expect("next original read");
            let PortMessage::ReadEpisode(next) = next else {
                panic!("rearmed reader transfers the next original source");
            };
            assert_eq!(next.raw, b"next\n");
            next.retire(false).unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        });
        port.close(&handle);
    }

    /// Full `open_port({fd, In, Out}, [eof, binary])` round-trip over a pair of
    /// OWNED OS pipes (no `unsafe`, no inherited-fd assumption): bytes written
    /// to the `In` pipe arrive as `{Port, {data, _}}`, bytes the port writes go
    /// out the `Out` pipe, and closing the `In` write-end delivers `{Port, eof}`
    /// (the `eof` option keeps the port open instead of terminating it).
    ///
    /// This exercises the real reader task + channel + write path that
    /// `Port::open_fd_streams` shares with spawn ports -- the same machinery the
    /// integer-fd `Port::open_fd` resolver feeds with `tokio::io::stdin/stdout`
    /// for the peer `{fd, 0, 1}` case.
    #[test]
    fn open_fd_streams_round_trips_over_owned_pipes() {
        use tokio::net::unix::pipe;

        let handle = local_handle();
        let _enter = handle.enter();

        // pipe_in:  test writes `feed_w` -> port reads `port_read`.
        // pipe_out: port writes `port_write` -> test reads `out_r`.
        let (feed_w, port_read) = pipe::pipe().expect("pipe_in");
        let (port_write, mut out_r) = pipe::pipe().expect("pipe_out");

        let config = PortConfig {
            binary_mode: true,
            eof: true,
            ..Default::default()
        };
        let notify = Arc::new(Notify::new());
        let io_accounting = Arc::new(IoAccounting::new());
        let mut port = Port::open_fd_streams_with_io_accounting(
            port_read,
            Box::new(port_write),
            &config,
            make_port_id(50),
            test_owner(),
            &handle,
            notify,
            Arc::clone(&io_accounting),
        );

        // 1. Feed bytes into the `In` pipe -> port delivers a Data message.
        let mut feed_w = feed_w;
        handle.block_on(async {
            feed_w.write_all(b"ping\n").await.expect("feed write");
            feed_w.flush().await.expect("feed flush");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        });
        let data = port.drain_messages().into_iter().find_map(|m| match m {
            PortMessage::Data(b) => Some(b),
            _ => None,
        });
        assert_eq!(
            data.expect("fd port must deliver Data from the In pipe"),
            b"ping\n",
            "the In-pipe bytes must arrive as a Data message"
        );

        // 2. port_command/2 -> bytes go out the `Out` pipe.
        port.write(b"pong\n").expect("fd port write must succeed");
        let mut out_buf = vec![0u8; 5];
        handle.block_on(async {
            out_r.read_exact(&mut out_buf).await.expect("read Out pipe");
        });
        assert_eq!(
            &out_buf, b"pong\n",
            "port_command bytes must reach the Out pipe"
        );
        assert_eq!(
            io_accounting.totals(),
            (5, 5),
            "fd reader and writer completions must update the captured VM handle"
        );

        // 3. Close the In write-end -> EOF. With `eof: true` the port delivers
        //    `{Port, eof}` and stays open (no terminating Exit signal).
        drop(feed_w);
        handle.block_on(async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        });
        let msgs = port.drain_messages();
        assert!(
            msgs.iter().any(|m| matches!(m, PortMessage::Eof)),
            "closing the In pipe with eof:true must deliver Eof, got {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, PortMessage::Exit)),
            "eof:true must suppress the terminating Exit signal, got {msgs:?}"
        );

        port.close(&handle);
    }

    // -----------------------------------------------------------------------
    // Busy-port output queue + watermark (chunk 1)
    // -----------------------------------------------------------------------

    #[test]
    fn busy_limits_default_band_matches_otp() {
        // OTP `erl_bif_port.c:824-825`: default high = 8192, low = high / 2.
        let d = BusyLimits::default_band();
        assert_eq!(d.high, 8192);
        assert_eq!(d.low, 4096);
        assert!(!d.is_disabled());
        assert!(BusyLimits::DISABLED.is_disabled());
    }

    #[test]
    fn small_write_never_busies_and_drains_to_zero() {
        // A payload well under the default 8192 high watermark: the port must
        // never go busy, and once the write has flushed (block_on drives the
        // trap future to completion off-slot) the queue drains back to zero.
        let handle = local_handle();
        let cfg = raw_config("/bin/cat", vec![]);
        let id = make_port_id(40);
        let notify = Arc::new(Notify::new());
        let mut port = Port::spawn(&cfg, id, test_owner(), &handle, notify)
            .expect("spawn /bin/cat must succeed");

        let result = {
            let _guard = handle.enter();
            port.write(b"ping\n")
        };
        result.expect("write must succeed");

        assert_eq!(
            port.queue_size(),
            0,
            "queue must drain to zero after the write flushes"
        );
        assert!(
            !port.is_busy(),
            "a sub-watermark write must not busy the port"
        );

        port.close(&handle);
    }

    /// An `AsyncWrite` sink whose writes never complete: `poll_write` parks
    /// forever. Lets a test hold the port's output queue full so the
    /// high-watermark busy edge is observable without racing a real drain.
    struct StalledWriter;

    impl AsyncWrite for StalledWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<Result<usize, std::io::Error>> {
            std::task::Poll::Pending
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), std::io::Error>> {
            std::task::Poll::Pending
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), std::io::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn high_watermark_sets_busy_flag() {
        // Enqueue past the high watermark with a stalled sink so the write
        // future parks (never drains): the enqueue accounting + busy edge run
        // synchronously in `write`, so both are observable deterministically.
        let handle = local_handle();
        let cfg = PortConfig {
            binary_mode: true,
            // Tiny band: high = 2, low = 1.
            busy_limits_port: BusyLimits { low: 1, high: 2 },
            ..Default::default()
        };
        let notify = Arc::new(Notify::new());
        let mut port = Port::open_fd_streams(
            tokio::io::empty(),
            Box::new(StalledWriter),
            &cfg,
            make_port_id(41),
            test_owner(),
            &handle,
            notify,
        );

        // Force the on-slot trap path so `write` spawns the (stalled) future
        // instead of `block_on`-ing it, which would hang the test thread.
        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let out = {
            let _guard = handle.enter();
            port.write(b"12345678")
        };
        dreamvm_resources::async_bif::clear_current_pid();

        let trapped_without_suspend = matches!(
            out,
            Ok(PortWrite {
                outcome: SelectedPortWriteOutcome::Command(
                    dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(_)
                ),
                suspended: false
            })
        );
        assert!(
            trapped_without_suspend,
            "an on-slot write to a NON-busy port must trap for the write itself \
             and report OTP's ERTS_PORT_OP_DONE, not a suspend"
        );
        assert_eq!(
            port.queue_size(),
            8,
            "the stalled write leaves all 8 bytes queued"
        );
        assert!(
            port.is_busy(),
            "queueing 8 bytes past a high watermark of 2 must busy the port"
        );
    }

    #[test]
    fn selected_trace_write_retains_accepted_frame_after_receiver_wake_panics() {
        use std::future::Future;
        struct PanickingWake;
        impl std::task::Wake for PanickingWake {
            fn wake(self: Arc<Self>) {
                panic!("trace receiver wake");
            }
            fn wake_by_ref(self: &Arc<Self>) {
                panic!("trace receiver wake");
            }
        }
        let (start, mut receiver) = oneshot::channel();
        let waker = std::task::Waker::from(Arc::new(PanickingWake));
        let mut context = std::task::Context::from_waker(&waker);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );
        let queue = Arc::new(AtomicU64::new(0));
        let write = PreparedSelectedTraceOsWrite {
            start,
            framed: vec![131, 97, 7],
            packet_header_len: 0,
            payload_len: 3,
            order: Arc::new(SelectedPortWriteOrder::default()),
            turn: PreparedSelectedPortWriteTurn::new(),
            io_accounting: Arc::new(IoAccounting::new()),
            out_queue_bytes: Arc::clone(&queue),
            busy: Arc::new(AtomicBool::new(false)),
            limits: BusyLimits::default(),
            profile_activity: None,
        };
        let outcome = write.commit_contained();
        assert!(
            outcome.delivered,
            "receiver wake follows actual accepted publication"
        );
        assert!(outcome.incidents[1].is_some());
        let (turn, frame) = receiver
            .try_recv()
            .expect("the exact frame remains received once");
        assert_eq!(frame, vec![131, 97, 7]);
        assert_eq!(queue.load(Ordering::Acquire), 3);
        assert!(outcome.retire().is_err());
        drop(turn);
        assert!(receiver.try_recv().is_err(), "no accepted frame replay");
    }

    #[test]
    fn selected_send_write_returns_exact_source_off_slot() {
        let handle = local_handle();
        let cfg = PortConfig {
            binary_mode: true,
            ..Default::default()
        };
        let mut port = Port::open_fd_streams(
            tokio::io::empty(),
            Box::new(tokio::io::sink()),
            &cfg,
            make_port_id(42),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        );
        let source = OwnedTerm::portable_atom(erly_symbols::Atom::known("exact_message"));
        let write = {
            let _guard = handle.enter();
            port.write_owned_return(vec![1, 2, 3], SelectedPortWriteReturn::Owned(source))
        };
        let write = match write {
            Ok(write) => write,
            Err(_) => panic!("off-slot sink write rejected"),
        };
        let SelectedPortWriteOutcome::Return(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                SelectedPortWriteReturn::Owned(source),
            ),
        ) = write.outcome
        else {
            panic!("off-slot send write must return its retained source");
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("exact_message")
        );
    }

    #[test]
    fn selected_send_write_rejection_returns_exact_source() {
        let handle = local_handle();
        let cfg = PortConfig {
            binary_mode: true,
            packet: PacketMode::N1,
            ..Default::default()
        };
        let mut port = Port::open_fd_streams(
            tokio::io::empty(),
            Box::new(tokio::io::sink()),
            &cfg,
            make_port_id(40),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        );
        let source = OwnedTerm::portable_atom(erly_symbols::Atom::known("retained"));
        let Err((error, SelectedPortWriteReturn::Owned(source))) = port.write_owned_return(
            vec![0; usize::from(u8::MAX) + 1],
            SelectedPortWriteReturn::Owned(source),
        ) else {
            panic!("packet overflow must reject with its exact return source");
        };
        assert_eq!(error, SelectedPortWriteError::Badarg);
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("retained")
        );
        assert_eq!(port.bytes_out.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn selected_busy_send_write_installs_owned_return_trap() {
        let (handle, mut port) = busy_sink_port(39);
        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let write = {
            let _guard = handle.enter();
            port.write_owned_return(
                b"hi".to_vec(),
                SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(
                    erly_symbols::Atom::known("parked_message"),
                )),
            )
        };
        dreamvm_resources::async_bif::clear_current_pid();
        let write = match write {
            Ok(write) => write,
            Err(_) => panic!("busy send write rejected before trap admission"),
        };
        assert!(write.suspended);
        let SelectedPortWriteOutcome::Return(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future),
        ) = write.outcome
        else {
            panic!("busy selected send must own its return through the trap");
        };

        port.close(&handle);
        assert!(matches!(
            handle
                .block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(2), future).await
                })
                .expect("close must settle the retained send return"),
            dreamvm_error::TrapCompletion::Resume(_)
        ));
    }

    #[test]
    fn disabled_limits_never_busy() {
        // `{busy_limits_port, disabled}`: even a huge stalled enqueue must not
        // busy the port.
        let handle = local_handle();
        let cfg = PortConfig {
            binary_mode: true,
            busy_limits_port: BusyLimits::DISABLED,
            ..Default::default()
        };
        let notify = Arc::new(Notify::new());
        let mut port = Port::open_fd_streams(
            tokio::io::empty(),
            Box::new(StalledWriter),
            &cfg,
            make_port_id(42),
            test_owner(),
            &handle,
            notify,
        );

        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let _ = {
            let _guard = handle.enter();
            port.write(&vec![0u8; 1_000_000])
        };
        dreamvm_resources::async_bif::clear_current_pid();

        assert_eq!(
            port.queue_size(),
            1_000_000,
            "queue tracks even when disabled"
        );
        assert!(
            !port.is_busy(),
            "a disabled busy band must never mark the port busy"
        );
    }

    // -----------------------------------------------------------------------
    // Busy-port suspend / resume back-pressure (chunk 2)
    // -----------------------------------------------------------------------

    /// Build a busy write-only port over an infinite sink (writes always
    /// succeed once the sender is un-busied), pre-marked busy to simulate a
    /// full output queue from a prior sender.
    fn busy_sink_port(id: u64) -> (tokio::runtime::Handle, Port) {
        let handle = local_handle();
        let cfg = PortConfig {
            binary_mode: true,
            busy_limits_port: BusyLimits { low: 1, high: 2 },
            ..Default::default()
        };
        let notify = Arc::new(Notify::new());
        let port = Port::open_fd_streams(
            tokio::io::empty(),
            Box::new(tokio::io::sink()),
            &cfg,
            make_port_id(id),
            test_owner(),
            &handle,
            notify,
        );
        // Simulate a full output queue left behind by an earlier command.
        port.out_queue_bytes.store(100, Ordering::Release);
        port.busy.store(true, Ordering::Release);
        (handle, port)
    }

    #[test]
    fn queued_write_completes_when_its_caller_dies_before_the_producer_runs() {
        // A current-thread runtime runs nothing until driven, so the caller's
        // trap is dropped before the producer task is ever polled.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let handle = runtime.handle().clone();
        let _entered = handle.enter();
        let cfg = PortConfig {
            binary_mode: true,
            busy_limits_port: BusyLimits { low: 1, high: 2 },
            ..Default::default()
        };
        let mut port = Port::open_fd_streams(
            tokio::io::empty(),
            Box::new(tokio::io::sink()),
            &cfg,
            make_port_id(61),
            test_owner(),
            &handle,
            Arc::new(Notify::new()),
        );
        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let write = {
            let _guard = handle.enter();
            port.write(&[7_u8; 64])
        };
        dreamvm_resources::async_bif::clear_current_pid();
        let Ok(PortWrite {
            outcome:
                SelectedPortWriteOutcome::Command(
                    dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future),
                ),
            ..
        }) = write
        else {
            panic!("an attributed write traps");
        };
        assert_eq!(port.queue_size(), 64);
        assert!(port.is_busy());

        drop(future);
        runtime.block_on(tokio::time::sleep(std::time::Duration::from_millis(100)));

        assert_eq!(port.queue_size(), 0, "the accepted command drains");
        assert!(!port.is_busy(), "the busy edge clears");
    }

    #[test]
    fn busy_port_suspends_sender_until_drain() {
        let (handle, mut port) = busy_sink_port(43);

        // A new sender arriving while the port is busy must suspend (case (b)):
        // its write future parks on the busy notify and does not resolve.
        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let trap = {
            let _g = handle.enter();
            port.write(b"hi")
        };
        dreamvm_resources::async_bif::clear_current_pid();
        let write = trap.expect("on-slot write must trap");
        assert!(
            write.suspended,
            "a write that finds the port busy must report OTP's ERTS_PORT_OP_BUSY"
        );

        let SelectedPortWriteOutcome::Command(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(fut),
        ) = write.outcome
        else {
            panic!("expected a selected Trap future for the suspended sender");
        };

        let outcome = handle.block_on(async {
            tokio::time::timeout(std::time::Duration::from_millis(150), fut).await
        });
        assert!(
            outcome.is_err(),
            "a sender must stay suspended while the port is busy (never resolved)"
        );
        // The command was NOT enqueued while suspended (OTP defers the enqueue
        // until the retry succeeds): the queue is unchanged at the pre-set 100.
        assert_eq!(
            port.queue_size(),
            100,
            "a suspended command must not enqueue"
        );
    }

    #[test]
    fn drained_port_resumes_suspended_sender() {
        let (handle, mut port) = busy_sink_port(44);

        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let trap = {
            let _g = handle.enter();
            port.write(b"hi")
        };
        dreamvm_resources::async_bif::clear_current_pid();

        let SelectedPortWriteOutcome::Command(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(fut),
        ) = trap.expect("on-slot write must trap").outcome
        else {
            panic!("expected a selected Trap future for the suspended sender");
        };

        // Drain the port below the low watermark and fire the resume notify,
        // exactly as a completing write does on the busy -> non-busy edge.
        port.out_queue_bytes.store(0, Ordering::Release);
        port.busy.store(false, Ordering::Release);
        port.busy_notify.notify_waiters();

        // The suspended sender wakes, enqueues its retried command, and writes
        // to the sink.

        assert!(matches!(
            handle
                .block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(2), fut).await
                })
                .expect("resumed sender must resolve, not time out"),
            dreamvm_error::TrapCompletion::Resume(_)
        ));
    }

    #[test]
    fn selected_busy_close_wakes_without_enqueuing_the_suspended_command() {
        let (handle, mut port) = busy_sink_port(45);

        dreamvm_resources::async_bif::set_current_pid(test_owner());
        let write = {
            let _g = handle.enter();
            port.write(b"hi")
        }
        .expect("selected busy write must trap");
        dreamvm_resources::async_bif::clear_current_pid();
        assert!(write.suspended);
        let SelectedPortWriteOutcome::Command(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future),
        ) = write.outcome
        else {
            panic!("busy selected write must carry a destination trap");
        };

        port.close(&handle);
        assert!(matches!(
            handle
                .block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(2), future).await
                })
                .expect("close must wake the suspended sender"),
            dreamvm_error::TrapCompletion::Resume(_)
        ));
        assert_eq!(
            port.queue_size(),
            100,
            "the command waiting at close never enters the output queue"
        );
    }
}
