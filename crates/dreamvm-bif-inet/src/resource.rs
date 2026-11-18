//! TCP listener and connected-socket resources.
//!
//! Listener and socket handles are typed DREAM resources backed by per-VM
//! registries. Resource internals live behind `Arc`s so a BIF can clone the
//! state inside `Resource::with_value` and then await outside that closure.
//!
//! Connected streams use independent owned read and write halves. A passive
//! receive or active reader can therefore wait without holding the write path.
//! The active reader owns the read half while armed and observes shared packet,
//! delivery-mode, delimiter, header, and active-budget state.
//!
//! Each resource records its controlling process. Active deliveries consult
//! that owner, ownership transfer updates it, and process-exit cleanup closes
//! matching resources. Close signals the reader task, removes the registry
//! entry, and lets the final owned halves release the host descriptor.
//!
//! Endpoint addresses are immutable after connection and cached for
//! synchronous `sockname` and `peername` queries. No close or endpoint query
//! blocks a scheduler thread.

use std::net::SocketAddr;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use dreamvm_term::Pid;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixDatagram, UnixListener, UnixStream};
use tokio::sync::Mutex as TokioMutex;
mod classic_output;
mod datagram;
mod framing;
mod halves;
mod kernel_opts;
mod listener;
mod reader;
mod sctp;
mod sendfile;
mod setters;
mod state;
mod stats;
mod terminal;
pub(crate) use classic_output::{ClassicSocketSendReply, PreparedClassicSocketSend};
pub(crate) use datagram::{DatagramSocket, recv_datagram_ordinal};
use framing::FrameError;
#[cfg(test)]
use framing::try_extract_frame;
pub(crate) use framing::try_extract_frame_limited;
pub(crate) use framing::{FrameMode, try_buffered_frame};
pub use halves::Endpoint;
#[cfg(test)]
use halves::poll_retrying_transient;
pub(crate) use halves::{
    AcceptedStream, ListenerKind, OwnedReadHalf, OwnedWriteHalf, SocketDescriptor,
    bound_unix_socket, classic_unix_sockaddr, socket2_endpoint, unix_addr_path, unix_sockaddr,
};
#[cfg(any(test, not(feature = "getopts-requested-kernel")))]
pub(crate) use kernel_opts::read_kernel_opts;
#[cfg(any(
    any(target_os = "linux", target_os = "android"),
    not(any(target_os = "linux", target_os = "android"))
))]
use kernel_opts::read_priority_opt;
#[cfg(feature = "getopts-requested-kernel")]
pub(crate) use kernel_opts::{KernelOptMask, read_requested_kernel_opts};
pub(crate) use kernel_opts::{KernelOptSnapshot, MulticastInterface, read_external_kernel_opts};
pub(crate) use listener::ListenerCell;
use listener::listener_closed_error;
pub use listener::{ListenerState, listener_accept, listener_close};
#[cfg(test)]
use reader::ACTIVE_FRAME_PUBLISHED;
#[cfg(test)]
use reader::drain_active_frames_locked;
#[cfg(test)]
use reader::publish_active_terminal;
pub use reader::{socket_local_addr, socket_peer_addr, spawn_socket_reader};
pub(crate) async fn publish_classic_active_input(
    inner: &SocketInner,
    buffer: &[u8],
    result: std::io::Result<usize>,
    route: &ClassicActiveDelivery,
) -> bool {
    let Some(_activity) = reader::admit_active_reader_work(inner).await else {
        return false;
    };
    reader::publish_active_input(inner, result, buffer, &route.sender, &route.waker).await
}

pub(crate) async fn publish_classic_buffered_input(
    inner: &SocketInner,
    route: &ClassicActiveDelivery,
) -> bool {
    let Some(_activity) = reader::admit_active_reader_work(inner).await else {
        return false;
    };
    reader::publish_buffered_input(inner, &route.sender, &route.waker).await
}

use sctp::unsupported_for_sctp;
pub(crate) use sctp::{SctpDescriptor, SctpPendingConnectReceipt};
pub(crate) use sendfile::{ClassicSendfileWorkerUnavailable, socket_sendfile_selected};
#[cfg(any(
    any(target_os = "linux", target_os = "android"),
    any(target_os = "freebsd", target_os = "netbsd"),
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    ))
))]
pub use setters::socket_set_nopush;
pub use setters::{
    namespace_socket, socket_set_broadcast, socket_set_ipv6_v6only, socket_set_keepalive,
    socket_set_linger, socket_set_nodelay, socket_set_recbuf, socket_set_recvtclass,
    socket_set_recvtos, socket_set_reuseaddr, socket_set_sndbuf, socket_set_tos, socket_set_ttl,
};
#[cfg(any(
    all(
        unix,
        not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
    ),
    not(all(
        unix,
        not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
    ))
))]
pub use setters::{reuseport_bound_udp_socket, socket_set_reuse_port};
#[cfg(any(unix, not(unix)))]
pub use setters::{
    socket_set_dontroute, socket_set_keepcnt, socket_set_keepidle, socket_set_keepintvl,
    socket_set_recvttl, socket_set_tclass,
};
#[cfg(any(
    any(target_os = "linux", target_os = "android"),
    not(any(target_os = "linux", target_os = "android"))
))]
pub use setters::{socket_set_priority, socket_set_user_timeout};
pub(crate) use state::{ClassicActiveDelivery, active_budget_for};
pub use state::{PacketMode, SocketState, SoftOpts};
use stats::publish_output_drain;
pub(crate) use stats::{
    PreparedDeferredShutdown, PreparedOutputSubscriptions, SocketStats, socket_driver_is_connected,
    socket_shutdown_driver_invalid, socket_shutdown_driver_or_defer,
};
#[cfg(test)]
use terminal::NormalizedTerminal;
#[cfg(test)]
use terminal::normalized_terminal;
use terminal::{IoDirection, IoErrorDelivery, IoTerminal, PeerEofDelivery, TerminalReason};

/// Current input role of the original stream, independent of active intent.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TcpRole {
    /// An opened or bound descriptor, without a selected connection role.
    Open,
    /// A listening descriptor with no current ACCEPT selection.
    Listening,
    /// A listener serving its original single ACCEPT slot.
    Accepting,
    /// A listener serving its original multi-accept list.
    MultiAccepting,
    /// A connection awaiting its original output completion.
    Connecting,
    /// A connected stream serving current-role byte input and output.
    Connected,
}

/// Internal mutable state for a connected TCP socket.
///
/// The stream is split into an independent read half and write half so that a
/// `recv` in flight does not block a concurrent `send` (and vice versa). Each
/// half lives behind its own `Mutex` and is reached through its own `Arc`, so
/// the read and write paths share no lock: a blocking `recv` holds only the
/// read-half mutex, leaving the write-half mutex free for a concurrent `send`.
///
/// The read half uses a `tokio::sync::Mutex` because `socket_recv` awaits on
/// it (`recv` is genuinely async). The write half likewise uses a tokio mutex
/// for `socket_send`.
///
/// Addresses (`peer_addr`, `local_addr`) are cached at construction because
/// they are immutable for a connected socket's lifetime.
#[derive(Clone)]
pub(crate) struct SocketInner {
    pub(crate) tcp_callback: Arc<crate::ClassicTcpCallback>,
    // The same option authority is lent to canonical queue admission/drain.
    pub(crate) soft_opts: Arc<std::sync::Mutex<SoftOpts>>,
    // Lock order: option_callback (when used), role, descriptor selection.
    // The same role guards FDOPEN and synchronous input polls; no guard awaits.
    pub(crate) role: Arc<std::sync::Mutex<TcpRole>>,
    pub(crate) passive_receive: crate::passive_receive::PassiveReceiveSlot,
    /// Serialize a complete synchronous SETOPTS callback with active framing.
    /// The callback may arm the reader before later encoded options apply.
    /// No guard crosses an await; framing takes this before its option/buffer locks.
    pub(crate) option_callback: Arc<std::sync::Mutex<()>>,
    allocation_context: Option<dreamvm_alloc::AccountingContext>,
    port_activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    pub(crate) read_half: Arc<TokioMutex<Option<OwnedReadHalf>>>,
    /// Signals a passive receive when the active reader returns ownership of
    /// the read half after `{active, once | N}` exhausts its delivery credit.
    ///
    /// The `Option` in [`Self::read_half`] is the durable ownership state. A
    /// waiter arms this notification before inspecting that state, so a
    /// handoff cannot be lost even though `notify_waiters` stores no permit.
    /// The active reader parks rather than exiting and takes the same half back
    /// on reactivation, which preserves one reader task per socket.
    pub(crate) read_handoff: Arc<tokio::sync::Notify>,
    pub(crate) write_half: Arc<TokioMutex<Option<OwnedWriteHalf>>>,
    /// Signals every waiter on this socket that it has been closed. Notified by
    /// `socket_close` so a `close/1` issued while the active-mode reader is
    /// parked in `read().await` (no inbound data, no EOF) does not deadlock,
    /// and so a passive `gen_tcp:recv/2,3` parked on the same descriptor ends
    /// with `{error, closed}` the way OTP's does.
    ///
    /// `notify_waiters`, not `notify_one`: a close is a state transition every
    /// waiter must observe, and there can be more than one -- the active reader
    /// and a passive receive are different tasks on one descriptor. A
    /// single-waiter wakeup leaves the others parked forever.
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
    /// Durable "this socket has been closed" state, paired with [`Self::shutdown`].
    ///
    /// A broadcast notification stores no permit for a waiter that arrives
    /// after it fires, so the flag carries the same fact for anyone who was not
    /// yet registered. `socket_close` sets it BEFORE notifying, and every
    /// waiter arms its `Notified` before reading it, so a close landing in the
    /// gap between the two is caught by one of them rather than missed by both.
    ///
    /// The listener cells encode this state as an emptied cell instead; a
    /// connected socket cannot, because its halves live behind async mutexes a
    /// synchronous `gen_tcp:close/1` must not take.
    pub(crate) closed: Arc<std::sync::atomic::AtomicBool>,
    /// Set (before [`Self::closed`]) when the close drops queued output: a
    /// `send_timeout_close` expiry or an abortive `{linger, {true, 0}}` close.
    /// A committed write blocked on a silent peer ends on seeing both flags;
    /// an ordinary close lets it finish, as OTP flushes the queue first.
    pub(crate) discard_output: Arc<std::sync::atomic::AtomicBool>,
    /// Shared descriptor of the underlying TCP socket, kept across read and
    /// write halves. Used by `inet:setopts/2` and `inet:getopts/2` to apply and
    /// read kernel socket options synchronously via `socket2::SockRef` without
    /// needing to lock the async read/write mutexes.
    pub(crate) socket_fd: Arc<SocketDescriptor>,
    /// Birth endpoint used only to retain the original inet_db backend module.
    /// Runtime endpoint queries inspect the current selected descriptor.
    pub(crate) local_addr: Option<Endpoint>,
    /// Half-close policy: whether reaching EOF on the read side also closes the
    /// write side.
    ///
    /// `true` (the default, matching OTP's `exitf = 1`): on peer-FIN (EOF),
    /// close the full socket -- `tcp_closed` is delivered and the write half is
    /// dropped. `false` (OTP `{exit_on_close, false}`): on peer-FIN, drop only
    /// the read half via `desc_close_read`; the write half stays open so the
    /// caller can still send until it calls `gen_tcp:close/1`.
    ///
    /// Stored inside `SocketInner` (rather than as a plain bool in
    /// `SocketState`) because `spawn_socket_reader` and `socket_recv` receive
    /// only a `SocketInner` clone and need to consult it at EOF time.
    ///
    /// OTP: `inet_descriptor.exitf` in
    /// `erts/emulator/drivers/common/inet_drv.c:1240`; set by
    /// `INET_LOPT_EXITONCLOSE` in `inet_set_opts` (line 7009); consulted in
    /// `tcp_recv_closed` (line 12713) and `tcp_recv_error` (line 12761).
    pub(crate) exit_on_close: Arc<std::sync::atomic::AtomicI32>,
    /// Serializes the decide-register-arm sequence of `{active, _}` setopts,
    /// which any process holding the socket may run from any scheduler.
    pub(crate) active_transition: Arc<std::sync::Mutex<()>>,
    /// Directional terminal I/O state for the classic inet descriptor.
    ///
    /// OTP closes a descriptor exactly once when a reset is discovered, then
    /// retains one delayed result for the opposite passive operation. Keeping
    /// that transition behind one short-held mutex makes a concurrent reader
    /// and writer agree on which operation discovered the reset and prevents a
    /// duplicate active error/close publication.
    io_terminal: Arc<std::sync::Mutex<IoTerminal>>,
    /// Leftover bytes carried between passive-mode `recv` calls under a framed
    /// `{packet, _}` mode. A single kernel read can deliver more than one frame
    /// (or a partial frame); framed `recv` parses one complete frame from this
    /// buffer and retains the remainder for the next call. Empty (and unused)
    /// in raw mode, where each `recv` returns whatever the kernel hands over.
    ///
    /// OTP: the inet driver's per-descriptor `i_buf`/`i_ptr` accumulation
    /// (`erts/emulator/drivers/common/inet_drv.c`), consulted by
    /// `tcp_remain`/`tcp_deliver` to split framed packets.
    pub(crate) recv_buf: Arc<TokioMutex<Vec<u8>>>,
    /// HTTP parse state for `{packet, http | http_bin}` mode: `0` => expect a
    /// start-line (request/status line), `1` => expect a header line. Mirrors
    /// OTP's per-descriptor `statep` consulted by `packet_parse_http`
    /// (`erts/emulator/beam/packet_parser.c`). Reset to `0` at end-of-headers.
    ///
    /// Carried as an `Arc<AtomicU8>` inside `SocketInner` (rather than a field
    /// on `SocketState`) because `socket_recv_http` drives the parse from a
    /// `SocketInner` clone outside the `Resource::with_value` boundary and must
    /// read-modify-write the state across recv calls.
    pub(crate) http_state: Arc<std::sync::atomic::AtomicU8>,
    /// Live byte / packet counters backing `inet:getstat/1,2`.
    ///
    /// Lives on `SocketInner` (not `SocketState`) because both the passive
    /// `recv`/`send` BIFs and the off-thread active-mode reader hold only a
    /// `SocketInner` clone; the counters must be reachable from every delivery
    /// path. OTP keeps the equivalent counters per descriptor
    /// (`erts/emulator/drivers/common/inet_drv.c`: `recv_oct`, `recv_cnt`,
    /// `recv_max`, `send_oct`, `send_cnt`, `send_max`).
    pub(crate) stats: Arc<SocketStats>,
    /// Remaining active-mode framing budget for the reader task: how many more
    /// packets it may frame-and-deliver before it must hold the rest of the
    /// stream *raw* in `recv_buf`.
    ///
    /// `-1` == unlimited (`{active, true}`); `0` == passive/exhausted (buffer
    /// raw, deliver nothing); `N > 0` == `N` packets left (`{active, once}` == 1,
    /// `{active, N}` == N). Set on every arm (from the [`ActiveMode`]) by
    /// `setopts`/`connect`; decremented by [`drain_active_frames`] per delivered
    /// packet.
    ///
    /// # Why the reader must be budget-aware (OTP parity)
    ///
    /// OTP's inet driver frames *lazily* at delivery: `{active, once}` frames
    /// exactly one packet, delivers it, reverts to passive, and holds the
    /// remaining bytes RAW in its accumulation buffer -- so a later
    /// `setopts({packet, _} | {mode, _})` re-frames that remainder under the
    /// *then-current* options (`inet_drv.c` `tcp_deliver`). DREAM's reader
    /// instead frames eagerly on read; without this budget it would greedily
    /// extract *every* complete frame the read buffer happens to contain and
    /// queue them pre-framed, so a mid-stream option change could never re-frame
    /// them. That mis-frames the ssh handshake: the client coalesces its version
    /// line and its first (binary) KEXINIT into one TCP segment; the server reads
    /// the version line under `{packet, line}` list mode, and the KEXINIT bytes
    /// -- which contain a `\n` -- were being chopped into a bogus list "line"
    /// instead of being held raw and re-framed as a binary packet after the
    /// `setopts({packet,0},{mode,binary})` that follows the version exchange
    /// (`ssh_connection_handler.erl:660`). Budget-gating holds that remainder raw.
    pub(crate) active_budget: Arc<std::sync::atomic::AtomicI64>,
    /// Poked by an active-mode arm (`setopts`/`connect`) so the reader re-drains
    /// the raw remainder already sitting in `recv_buf` under the *current* packet
    /// / mode options, without waiting for fresh socket bytes.
    ///
    /// Required because, after `{active, once}` holds a remainder raw and the
    /// owner re-arms with changed options, no new bytes may arrive (the ssh
    /// server has the client's KEXINIT buffered and the client is now waiting on
    /// the server) -- so the re-frame must be triggered proactively. The reader
    /// races this against its `read()` in the same `select!` as `shutdown`.
    pub(crate) rearm: Arc<tokio::sync::Notify>,
}

impl SocketInner {
    pub(crate) fn with_soft_opts<R>(&self, f: impl FnOnce(&SoftOpts) -> R) -> R {
        let guard = self.soft_opts.lock().expect("soft_opts mutex poisoned");
        f(&guard)
    }
}

/// Send bytes via a cloned `SocketInner` arc.
///
/// Locks only the write half, so a concurrent `socket_recv` (which locks the
/// read half) is not blocked.
///
/// Revocation receipt shared by the original ordinary output holders.
#[derive(Debug, Default)]
pub(crate) struct SocketOutputCohort {
    revoked: std::sync::atomic::AtomicBool,
    pub(crate) changed: tokio::sync::Notify,
}

impl SocketOutputCohort {
    pub(crate) fn is_revoked(&self) -> bool {
        self.revoked.load(std::sync::atomic::Ordering::Acquire)
    }

    async fn cancelled(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_revoked() {
                return;
            }
            changed.await;
        }
    }
}

/// Preadmitted replacement of the original ordinary-output cohort.
pub(crate) struct PreparedSocketOutputClear {
    stats: Arc<SocketStats>,
    socket: Arc<SocketDescriptor>,
    original: Arc<SocketOutputCohort>,
    next: Option<Arc<SocketOutputCohort>>,
}

impl PreparedSocketOutputClear {
    pub(crate) fn prepare(inner: &SocketInner) -> Self {
        let original = inner
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .output_cohort
            .clone();
        Self {
            stats: inner.stats.clone(),
            socket: inner.socket_fd.clone(),
            original,
            next: Some(Arc::new(SocketOutputCohort::default())),
        }
    }

    pub(crate) fn clear(self) {
        self.clear_if(|_| true);
    }

    fn clear_if(mut self, discard: impl FnOnce(&SocketDescriptor) -> bool) {
        let stats = Arc::clone(&self.stats);
        let mut history = stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.original) || !discard(&self.socket) {
            drop(history);
            return;
        }
        let drain = self.commit_locked(&mut history);
        drop(history);
        drain.finish();
    }

    fn commit_locked(&mut self, history: &mut stats::SocketStatsHistory) -> PendingOutputDrain {
        assert!(Arc::ptr_eq(&history.output_cohort, &self.original));
        let old = std::mem::replace(
            &mut history.output_cohort,
            self.next
                .take()
                .expect("one admitted replacement output cohort"),
        );
        history.output_busy = false;
        history.status_busy = false;
        // Every synchronous ordinary syscall holds this same history loan.
        old.revoked
            .store(true, std::sync::atomic::Ordering::Release);
        self.stats
            .pending_send
            .store(0, std::sync::atomic::Ordering::SeqCst);
        PendingOutputDrain {
            descriptor_wakes: [None, None],
            retired_timer: None,
            timer_wake: None,
            retired: self.socket.clear_queued_write(),
            wake: Some(old),
            // Clearing the queue does not execute or erase pending shutdown.
            deferred: None,
            first: history.empty_out_first.take(),
            batches: history.empty_out_batches.take(),
            retired_caller: None,
            reply: None,
            terminal: None,
            closing_notify: history.closing_notify.take(),
        }
    }
}

/// OTP: `gen_tcp:send/2`.
// Exact ordinary writer admission. This owns only scalar accounting and
// shares the already canonical SocketStats; it adds no output queue.
struct PendingSocketSend {
    stats: Arc<SocketStats>,
    socket: Option<Arc<SocketDescriptor>>,
    remaining: u64,
    cohort: Arc<SocketOutputCohort>,
    had_pending: bool,
    reply: ClassicSendReply,
    options: Option<Arc<std::sync::Mutex<SoftOpts>>>,
    callback: Option<Arc<crate::ClassicTcpCallback>>,
}

#[derive(Clone, Copy)]
enum ClassicSendReply {
    Immediate,
    LowWatermark,
    Timeout,
}

type PendingInetReply = (
    dreamvm_resources::socket_delivery::PreparedSocketNotice,
    Result<(), erly_symbols::Atom>,
);

#[derive(Default)]
struct PendingOutputDrain {
    descriptor_wakes: [Option<std::task::Waker>; 2],
    retired_timer: Option<crate::ClassicTcpSendTimeout>,
    timer_wake: Option<std::task::Waker>,
    retired_caller: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    reply: Option<PendingInetReply>,
    terminal: Option<Arc<tokio::sync::Notify>>,
    closing_notify: Option<Arc<tokio::sync::Notify>>,
    retired: Option<crate::socket_descriptor::QueuedWriteRetirement>,
    wake: Option<Arc<SocketOutputCohort>>,
    deferred: Option<PreparedDeferredShutdown>,
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    batches: Option<Vec<stats::OutputSubscriptionBatch>>,
}

impl PendingOutputDrain {
    fn finish(mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        // Clear every source before independent effects. Drop must not repeat
        // any publication or waker retirement if an earlier effect panics.
        let [read_wake, write_wake] = std::mem::take(&mut self.descriptor_wakes);
        let retired_timer = self.retired_timer.take();
        let timer_wake = self.timer_wake.take();
        let retired = self.retired.take();
        let retired_caller = self.retired_caller.take();
        let reply = self.reply.take();
        let terminal = self.terminal.take();
        let closing_notify = self.closing_notify.take();
        let wake = self.wake.take();
        let deferred = self.deferred.take();
        let first = self.first.take();
        let batches = self.batches.take();
        let effects = [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(wake) = read_wake {
                    wake.wake();
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(wake) = write_wake {
                    wake.wake();
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired_timer))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(wake) = timer_wake {
                    wake.wake();
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired_caller))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some((notice, result)) = reply {
                    notice.commit_inet_reply(result);
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(wake) = wake {
                    wake.changed.notify_waiters();
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(terminal) = terminal {
                    terminal.notify_waiters();
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(notify) = closing_notify {
                    notify.notify_one();
                }
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                publish_output_drain(deferred, first, batches)
            })),
        ];
        let mut first_incident = None;
        for result in effects {
            if let Err(incident) = result {
                if first_incident.is_none() {
                    first_incident = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        if let Some(incident) = first_incident {
            std::panic::resume_unwind(incident);
        }
    }
}

impl Drop for PendingOutputDrain {
    fn drop(&mut self) {
        self.flush();
    }
}

impl PendingSocketSend {
    fn admit(inner: &SocketInner, bytes: usize) -> Result<Self, std::io::Error> {
        let mut pending = Self::admit_from_stats(
            Arc::clone(&inner.stats),
            Some(Arc::clone(&inner.socket_fd)),
            bytes,
            None,
        )?;
        pending.options = Some(Arc::clone(&inner.soft_opts));
        pending.callback = Some(Arc::clone(&inner.tcp_callback));
        Ok(pending)
    }

    fn admit_classic(
        inner: &SocketInner,
        bytes: usize,
        timeout_zero: bool,
        caller: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
        timer: &mut Option<(crate::classic_tcp_callback::PreparedClassicSendTimer, u64)>,
        effects: &mut PendingOutputDrain,
    ) -> Result<Self, std::io::Error> {
        let mut history = inner
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let is_callback = caller.is_some();
        if let Some(caller) = caller {
            effects.retired_caller = inner.tcp_callback.replace_caller(caller.take());
        }
        let admitted = (|| {
            inner.preflight_io(IoDirection::Write)?;
            if *inner.role.lock().expect("TCP role mutex poisoned") != TcpRole::Connected {
                return Err(std::io::Error::from_raw_os_error(libc::ENOTCONN));
            }
            let mut pending = Self::admit_locked(
                &inner.stats,
                Some(Arc::clone(&inner.socket_fd)),
                bytes,
                Some((&inner.soft_opts, timeout_zero)),
                &mut history,
            )?;
            if is_callback
                && matches!(pending.reply, ClassicSendReply::LowWatermark)
                && let Some((timer, milliseconds)) = timer.take()
            {
                effects.timer_wake = timer.commit(milliseconds);
            }
            if is_callback {
                pending.callback = Some(Arc::clone(&inner.tcp_callback));
            }
            Ok(pending)
        })();
        if is_callback {
            let reply = match &admitted {
                Err(error) => Some(Err(crate::classic_error::classic_error_atom(error))),
                Ok(pending) => match pending.reply {
                    ClassicSendReply::Immediate => Some(Ok(())),
                    ClassicSendReply::Timeout => Some(Err(erly_symbols::Atom::known("timeout"))),
                    ClassicSendReply::LowWatermark => None,
                },
            };
            if let Some(result) = reply {
                effects.reply = inner
                    .tcp_callback
                    .take_caller()
                    .map(|notice| (notice, result));
            }
        }
        drop(history);
        admitted
    }

    #[cfg(test)]
    fn admit_accounting(stats: Arc<SocketStats>, bytes: usize) -> Result<Self, std::io::Error> {
        Self::admit_from_stats(stats, None, bytes, None)
    }

    fn admit_from_stats(
        stats: Arc<SocketStats>,
        socket: Option<Arc<SocketDescriptor>>,
        bytes: usize,
        options: Option<(&Arc<std::sync::Mutex<SoftOpts>>, bool)>,
    ) -> Result<Self, std::io::Error> {
        let mut history = stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::admit_locked(&stats, socket, bytes, options, &mut history)
    }

    fn admit_locked(
        stats: &Arc<SocketStats>,
        socket: Option<Arc<SocketDescriptor>>,
        bytes: usize,
        options: Option<(&Arc<std::sync::Mutex<SoftOpts>>, bool)>,
        history: &mut stats::SocketStatsHistory,
    ) -> Result<Self, std::io::Error> {
        let bytes =
            u64::try_from(bytes).map_err(|_| std::io::Error::other("send backlog overflow"))?;
        let previous = stats
            .pending_send
            .fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |pending| pending.checked_add(bytes),
            )
            .map_err(|_| std::io::Error::other("send backlog overflow"))?;
        // inet_output_count precedes the queue/write attempt, including framed
        // header bytes and accepted zero-length output.
        stats.record_send_locked(history, bytes as usize);
        let reply = if previous != 0
            && options.is_some_and(|(options, _)| {
                let options = options.lock().expect("soft options mutex poisoned");
                previous + bytes >= u64::from(options.high_watermark)
            }) {
            if options.is_some_and(|(_, zero)| zero) {
                // tcp_sendv enqueues, then replies timeout without setting busy.
                ClassicSendReply::Timeout
            } else {
                history.output_busy = true;
                history.status_busy = true;
                ClassicSendReply::LowWatermark
            }
        } else {
            ClassicSendReply::Immediate
        };
        let cohort = history.output_cohort.clone();
        Ok(Self {
            stats: Arc::clone(stats),
            socket,
            remaining: bytes,
            cohort,
            had_pending: previous != 0,
            reply,
            options: options.map(|(options, _)| Arc::clone(options)),
            callback: None,
        })
    }
    fn written(&mut self, bytes: usize) -> bool {
        let (current, drain) = self.written_deferred(bytes);
        drain.finish();
        current
    }

    // Home's typed first attempt captures effects without invoking notices,
    // shutdown continuations or waker retirement on that admission lease.
    fn written_deferred(&mut self, bytes: usize) -> (bool, PendingOutputDrain) {
        let bytes = bytes as u64;
        assert!(
            bytes <= self.remaining,
            "one write drains only its admitted buffer"
        );
        let mut history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            self.remaining = 0;
            return (false, PendingOutputDrain::default());
        }
        let mut retired = None;
        self.remaining -= bytes;
        let previous = self
            .stats
            .pending_send
            .fetch_sub(bytes, std::sync::atomic::Ordering::SeqCst);
        let wake = self.release_busy(&mut history, previous - bytes);
        let removed_timer = wake
            .as_ref()
            .and(self.callback.as_ref())
            .and_then(|callback| callback.remove_send_timer());
        let (retired_timer, timer_wake) = match removed_timer {
            Some((notice, wake)) => (Some(notice), wake),
            None => (None, None),
        };
        let reply = wake
            .as_ref()
            .and(self.callback.as_ref())
            .and_then(|callback| callback.take_caller())
            .map(|notice| (notice, Ok(())));
        let notices = if previous == bytes {
            if let Some(socket) = self.socket.as_ref() {
                retired = socket.clear_queued_write();
            }
            (
                history.deferred_shutdown.take(),
                history.empty_out_first.take(),
                history.empty_out_batches.take(),
                history.closing_notify.take(),
            )
        } else {
            (None, None, None, None)
        };
        drop(history);
        (
            true,
            PendingOutputDrain {
                descriptor_wakes: [None, None],
                retired_timer,
                timer_wake,
                retired,
                wake,
                reply,
                deferred: notices.0,
                first: notices.1,
                batches: notices.2,
                retired_caller: None,
                terminal: None,
                closing_notify: notices.3,
            },
        )
    }
    fn release_busy(
        &self,
        history: &mut stats::SocketStatsHistory,
        remaining: u64,
    ) -> Option<Arc<SocketOutputCohort>> {
        if history.output_busy
            && self.options.as_ref().is_some_and(|options| {
                remaining
                    <= u64::from(
                        options
                            .lock()
                            .expect("soft options mutex poisoned")
                            .low_watermark,
                    )
            })
        {
            history.output_busy = false;
            history.status_busy = false;
            Some(Arc::clone(&self.cohort))
        } else {
            None
        }
    }

    fn preflight(&self, inner: &SocketInner) -> Result<bool, std::io::Error> {
        let history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            return Ok(false);
        }
        inner.preflight_io(IoDirection::Write)?;
        drop(history);
        Ok(true)
    }

    fn failed(&self, inner: &SocketInner, error: std::io::Error) -> Result<(), std::io::Error> {
        let history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            return Ok(());
        }
        let (error, _, wake) =
            inner.settle_io_error(IoDirection::Write, error, IoErrorDelivery::PassiveCurrent);
        let reply = self
            .callback
            .as_ref()
            .and_then(|callback| callback.take_caller())
            .map(|notice| {
                (
                    notice,
                    Err(crate::classic_error::classic_error_atom(&error)),
                )
            });
        drop(history);
        PendingOutputDrain {
            descriptor_wakes: [None, None],
            retired_timer: None,
            timer_wake: None,
            reply,
            terminal: wake.then(|| Arc::clone(&inner.shutdown)),
            closing_notify: None,
            retired_caller: None,
            retired: None,
            wake: None,
            deferred: None,
            first: None,
            batches: None,
        }
        .finish();
        Err(error)
    }

    fn discard_half(&self, half: &mut Option<OwnedWriteHalf>) -> Result<(), std::io::Error> {
        let history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            return Ok(());
        }
        let retired = half.take();
        drop(history);
        drop(retired);
        Err(socket_closed_error())
    }

    fn try_write(&self, half: &OwnedWriteHalf, bytes: &[u8]) -> Option<std::io::Result<usize>> {
        let history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            return None;
        }
        // Ordinary output serializes history -> current role -> selection.
        // No guard crosses suspension; revocation cannot pass this syscall.
        let result = half.try_write(bytes);
        drop(history);
        Some(result)
    }

    fn poll_write(
        &self,
        cx: &mut Context<'_>,
        half: &mut OwnedWriteHalf,
        bytes: &[u8],
    ) -> Poll<Option<std::io::Result<usize>>> {
        let history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            return Poll::Ready(None);
        }
        let result = half.poll_queued_write(cx, bytes);
        drop(history);
        result.map(Some)
    }
}
impl Drop for PendingSocketSend {
    fn drop(&mut self) {
        let mut history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !Arc::ptr_eq(&history.output_cohort, &self.cohort) {
            self.remaining = 0;
            return;
        }
        let mut retired = None;
        let remaining = self.remaining;
        let previous = self
            .stats
            .pending_send
            .fetch_sub(remaining, std::sync::atomic::Ordering::SeqCst);
        self.remaining = 0;
        let wake = self.release_busy(&mut history, previous - remaining);
        // Retirement is not a successful output callback. In particular,
        // an abandoned start must not finish CURRENT merely by debiting bytes.
        let notices = if previous == remaining {
            if remaining != 0
                && let Some(socket) = self.socket.as_ref()
            {
                retired = socket.clear_queued_write();
            }
            (
                history.deferred_shutdown.take(),
                history.empty_out_first.take(),
                history.empty_out_batches.take(),
                history.closing_notify.take(),
            )
        } else {
            (None, None, None, None)
        };
        drop(history);
        PendingOutputDrain {
            descriptor_wakes: [None, None],
            retired_timer: None,
            timer_wake: None,
            retired,
            wake,
            reply: None,
            deferred: notices.0,
            first: notices.1,
            batches: notices.2,
            retired_caller: None,
            terminal: None,
            closing_notify: notices.3,
        }
        .finish();
    }
}

/// Construct the same FIFO write operation without publishing output effects.
/// On its first poll after host-trap admission, output accounting and scalar
/// backlog are admitted before the writer lock wait. Cancellation retires only
/// the remaining bytes; each successful host write drains them once.
#[cfg(test)]
pub fn socket_send(
    inner: &SocketInner,
    data: Vec<u8>,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    socket_send_command(inner, data, None)
}

/// Accept one listener send callback after host-trap admission.
/// A valid listening driver accepts the byte vector before replying enotconn.
/// Construction or cancellation before first poll has no accounting effect.
pub(crate) fn listener_send_port_command(
    listener: &ListenerState,
    command_bytes: usize,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    let inner = listener.clone_inner();
    let source = listener.classic_activity().cloned();
    async move {
        if inner.kind().is_none() {
            return Err(listener_closed_error());
        }
        if let Some(source) = source {
            source.record_driver_output(command_bytes);
        }
        Err(std::io::Error::from_raw_os_error(libc::ENOTCONN))
    }
}

/// Outcome of a synchronous nonblocking TCP send attempt on a scheduler slot.
pub(crate) enum SyncSocketSend<F> {
    /// Completed synchronously without parking or spawning a task.
    Completed(Result<(), std::io::Error>),
    /// Another writer holds the write half or has queued output; defer to the async queue.
    Contended(Vec<u8>),
    /// Admitted and partially (or zero-bytes) written before `WouldBlock`; finish asynchronously.
    Pending(F),
}

/// Attempt one nonblocking TCP port command send synchronously when uncontended.
///
/// If another writer holds `write_half` or has pending output bytes, returns
/// [`SyncSocketSend::Contended`] before admitting output accounting so FIFO
/// writer serialization and backpressure remain identical to [`socket_send_port_command`].
/// If `WouldBlock` occurs mid-buffer, hands the already-admitted remainder to
/// [`write_committed`] without double-billing driver or socket statistics.
pub(crate) fn try_socket_send_port_command_now(
    inner: &SocketInner,
    data: Vec<u8>,
    command_bytes: usize,
) -> SyncSocketSend<
    impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<>,
> {
    let Ok(wh) = Arc::clone(&inner.write_half).try_lock_owned() else {
        return SyncSocketSend::Contended(data);
    };
    if inner.stats.pending_output_bytes() != 0 {
        drop(wh);
        return SyncSocketSend::Contended(data);
    }
    if let Err(error) = inner.preflight_io(IoDirection::Write) {
        return SyncSocketSend::Completed(Err(error));
    }
    if let Some(source) = inner.port_activity.as_ref() {
        source.record_driver_output(command_bytes);
    }
    // tcp_inet_commandv accepts its driver callback but rejects a fresh
    // non-Connected send before tcp_sendv admits output accounting.
    if *inner.role.lock().expect("TCP role mutex poisoned") != TcpRole::Connected {
        return SyncSocketSend::Completed(Err(std::io::Error::from_raw_os_error(libc::ENOTCONN)));
    }
    let mut pending = match PendingSocketSend::admit(inner, data.len()) {
        Ok(pending) => pending,
        Err(error) => return SyncSocketSend::Completed(Err(error)),
    };
    if pending.cohort.is_revoked() {
        return SyncSocketSend::Completed(Ok(()));
    }
    if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
        return SyncSocketSend::Completed(if pending.cohort.is_revoked() {
            Ok(())
        } else {
            Err(socket_closed_error())
        });
    }
    match pending.preflight(inner) {
        Ok(true) => {}
        Ok(false) => return SyncSocketSend::Completed(Ok(())),
        Err(error) => return SyncSocketSend::Completed(Err(error)),
    }
    let Some(half) = wh.as_ref() else {
        return SyncSocketSend::Completed(Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        )));
    };
    let mut written = 0;
    while written < data.len() {
        let Some(result) = pending.try_write(half, &data[written..]) else {
            return SyncSocketSend::Completed(Ok(()));
        };
        match result {
            Ok(0) => {
                return SyncSocketSend::Completed(pending.failed(
                    inner,
                    std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "socket write returned zero",
                    ),
                ));
            }
            Ok(bytes) => {
                written += bytes;
                if !pending.written(bytes) {
                    return SyncSocketSend::Completed(Ok(()));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => return SyncSocketSend::Completed(pending.failed(inner, error)),
        }
    }
    if written == data.len() {
        return SyncSocketSend::Completed(Ok(()));
    }
    SyncSocketSend::Pending(finish_partial_socket_send(
        inner.clone(),
        wh,
        data,
        written,
        pending,
    ))
}

fn finish_partial_socket_send(
    inner: SocketInner,
    wh: tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>,
    data: Vec<u8>,
    written: usize,
    pending: PendingSocketSend,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    let policy = dreamvm_resources::native_trap::DetachPolicy::at_admission();
    let cohort = pending.cohort.clone();
    let task = policy.start(write_committed(inner.clone(), wh, data, written, pending));
    async move {
        tokio::select! {
            result = task => result.unwrap_or_else(|| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "send task ended",
                ))
            }),
            () = cohort.cancelled() => Ok(()),
            () = socket_closed_signal(&inner) => if cohort.is_revoked() { Ok(()) } else { Err(socket_closed_error()) },
        }
    }
}

/// Send one selected TCP command with its original, unframed byte envelope.
/// Accounting commits on first admitted poll, before any host write result.
pub(crate) fn socket_send_port_command(
    inner: &SocketInner,
    data: Vec<u8>,
    command_bytes: usize,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    socket_send_command(inner, data, Some(command_bytes))
}

fn socket_send_command(
    inner: &SocketInner,
    data: Vec<u8>,
    command_bytes: Option<usize>,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    let inner = inner.clone();
    let policy = dreamvm_resources::native_trap::DetachPolicy::at_admission();
    async move {
        // Host trap admission completes before this future can be polled.
        // Admit output once, before waiting for the existing writer lock.
        inner.preflight_io(IoDirection::Write)?;
        if let (Some(source), Some(bytes)) = (inner.port_activity.as_ref(), command_bytes) {
            source.record_driver_output(bytes);
        }
        // tcp_inet_commandv accepts its driver callback but rejects a fresh
        // non-Connected send before tcp_sendv admits output accounting.
        if *inner.role.lock().expect("TCP role mutex poisoned") != TcpRole::Connected {
            return Err(std::io::Error::from_raw_os_error(libc::ENOTCONN));
        }
        let mut pending = PendingSocketSend::admit(&inner, data.len())?;
        let cohort = pending.cohort.clone();
        // A close ends the wait for the writer lock. It also ends the caller's
        // wait for the write itself, but not the write: see `write_committed`.
        let wh = tokio::select! {
            wh = Arc::clone(&inner.write_half).lock_owned() => wh,
            () = cohort.cancelled() => return Ok(()),
            () = socket_closed_signal(&inner) => return if cohort.is_revoked() { Ok(()) } else { Err(socket_closed_error()) },
        };
        if !pending.preflight(&inner)? {
            return Ok(());
        }
        let Some(half) = wh.as_ref() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "socket is closed",
            ));
        };
        // Most sends fit the kernel buffer: finish them here with no task.
        let mut written = 0;
        while written < data.len() {
            let Some(result) = pending.try_write(half, &data[written..]) else {
                return Ok(());
            };
            match result {
                Ok(0) => {
                    return pending.failed(
                        &inner,
                        std::io::Error::new(
                            std::io::ErrorKind::WriteZero,
                            "socket write returned zero",
                        ),
                    );
                }
                Ok(bytes) => {
                    written += bytes;
                    if !pending.written(bytes) {
                        return Ok(());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return pending.failed(&inner, error),
            }
        }
        if written == data.len() {
            return Ok(());
        }
        // The kernel buffer is full and some or none of the bytes went out.
        // Like OTP's driver queue the remainder outlives a sender that dies,
        // so it runs on its own task (see `DetachPolicy`); a close ends only
        // this caller's wait for it.
        let task = policy.start(write_committed(inner.clone(), wh, data, written, pending));
        tokio::select! {
            result = task => result.unwrap_or_else(|| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "send task ended",
                ))
            }),
            () = cohort.cancelled() => Ok(()),
            () = socket_closed_signal(&inner) => if cohort.is_revoked() { Ok(()) } else { Err(socket_closed_error()) },
        }
    }
}

// The native provider borrows the original writer after serialization. Its
// selection retires or rejoins the admitted ordinary backlog before unlock.
struct NativeWriteSelection {
    source: crate::socket_descriptor::NativeWriteSource,
    socket: Arc<SocketDescriptor>,
    stats: Arc<SocketStats>,
}
impl NativeWriteSelection {
    fn new(inner: &SocketInner) -> Self {
        let source = inner.socket_fd.begin_native_write();
        Self {
            source,
            socket: Arc::clone(&inner.socket_fd),
            stats: Arc::clone(&inner.stats),
        }
    }
}
impl NativeWriteSelection {
    fn poll_write(
        &self,
        half: &OwnedWriteHalf,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let role = half.role.lock().expect("TCP role mutex poisoned");
        self.socket
            .poll_native_write(cx, bytes, *role == TcpRole::Connected, &self.source)
    }
}
impl Drop for NativeWriteSelection {
    fn drop(&mut self) {
        let _history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.socket
            .finish_native_write(self.stats.pending_output_bytes() != 0, &self.source);
    }
}

/// Finish an accepted send once the kernel buffer filled, holding the writer.
///
/// Ends early only when a close has asked for queued output to be dropped, in
/// which case the write half is released so the peer sees the close. An
/// ordinary close lets it finish, as OTP flushes the queue first.
async fn write_committed(
    inner: SocketInner,
    mut wh: tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>,
    data: Vec<u8>,
    mut written: usize,
    mut pending: PendingSocketSend,
) -> Result<(), std::io::Error> {
    if pending.cohort.is_revoked() {
        return Ok(());
    }
    let Some(s) = wh.as_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        ));
    };
    let cohort = pending.cohort.clone();
    enum WriteStep {
        Io(std::io::Result<usize>),
        Revoked,
        Closed,
    }
    while written < data.len() {
        let step = tokio::select! {
            result = std::future::poll_fn(|cx| pending.poll_write(cx, s, &data[written..])) => match result {
                Some(result) => WriteStep::Io(result), None => WriteStep::Revoked,
            },
            () = cohort.cancelled() => WriteStep::Revoked,
            () = output_discarded(&inner) => WriteStep::Closed,
        };
        match step {
            WriteStep::Revoked => return Ok(()),
            WriteStep::Closed => {
                return pending.discard_half(&mut wh);
            }
            WriteStep::Io(Ok(0)) => {
                return pending.failed(
                    &inner,
                    std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "socket write returned zero",
                    ),
                );
            }
            WriteStep::Io(Ok(bytes)) => {
                written += bytes;
                if !pending.written(bytes) {
                    return Ok(());
                }
            }
            WriteStep::Io(Err(error)) => return pending.failed(&inner, error),
        }
    }
    Ok(())
}

// tcp_reply_data tests deliver=port before its passive async-term branch.
// Count only the completed body, never incomplete reads or length prefixes.
pub(crate) fn record_passive_port_body(inner: &SocketInner, bytes: usize) {
    if inner.with_soft_opts(|opts| opts.deliver_term == 0)
        && !inner.closed.load(std::sync::atomic::Ordering::Acquire)
        && let Some(source) = inner.port_activity.as_ref()
    {
        source.record_driver_input(bytes);
    }
}

pub(crate) fn finish_classic_packet_too_large(inner: &SocketInner) -> std::io::Error {
    inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent)
}

pub(crate) fn finish_classic_input_error(
    inner: &SocketInner,
    error: std::io::Error,
) -> std::io::Error {
    inner
        .finish_io_error(IoDirection::Read, error, IoErrorDelivery::PassiveCurrent)
        .0
}

pub(crate) fn finish_classic_input_eof(inner: &SocketInner) -> std::io::Error {
    inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent)
}

/// Count the wire bytes consumed by a completed driver packet.
/// Incomplete input remains uncounted in the shared buffer across timeouts and
/// active/passive changes, as in `inet_drv.c::tcp_deliver`.
pub(crate) fn extract_received_frame(
    inner: &SocketInner,
    buffered: &mut Vec<u8>,
    mode: &FrameMode,
    delimiter: u8,
    packet_size: u32,
) -> Result<Option<Vec<u8>>, FrameError> {
    let before = buffered.len();
    let frame = try_extract_frame_limited(buffered, mode, delimiter, packet_size)?;
    if frame.is_some() {
        inner.stats.record_recv(before - buffered.len());
    }
    Ok(frame)
}

/// Receive bytes via a cloned `SocketInner` arc.
///
/// - `length == 0`: block until at least one byte (or EOF) arrives, then drain
///   everything already buffered without waiting on a fresh network read. A
///   single `read()` returns only as much as the kernel hands over in one call,
///   which can be a partial slice of what the peer already sent; OTP's
///   raw-mode `recv(S, 0)` returns all currently-available data. The
///   zero-duration-timeout drain loop mirrors the ssl crate's
///   `tls_socket_recv`: ready bytes are appended, a pending read ends the drain
///   without blocking on the network.
/// - `length > 0`: read exactly `length` bytes ([`socket_recv_exact`]).
///
/// Locks only the read half, so a concurrent `socket_send` is not blocked.
/// Only called in passive mode. An exhausted active reader task may still be
/// parked while returning ownership of the read half; this path waits for that
/// handoff instead of treating the temporary `None` as a closed descriptor.
///
/// OTP: `gen_tcp:recv/2,3`.
pub async fn socket_recv(inner: &SocketInner, length: usize) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    if length > 0 {
        return socket_recv_exact(inner, length).await;
    }
    let mut rh = passive_read_half(inner).await?;
    // Bytes an earlier receive left buffered (an exact receive that timed out
    // part-way, or a raw remainder from a framed mode) precede anything the
    // kernel holds, as in OTP's `tcp_recv` with an input buffer. The read
    // half is held, so no reader can add to the buffer meanwhile.
    {
        let mut buffered = inner.recv_buf.lock().await;
        if !buffered.is_empty() {
            let out = std::mem::take(&mut *buffered);
            inner.stats.record_recv(out.len());
            record_passive_port_body(inner, out.len());
            return Ok(out);
        }
    }
    match &mut *rh {
        Some(s) => {
            {
                // First read blocks until at least one byte (or EOF) arrives.
                let mut out = vec![0u8; 4096];
                let n = match s.read(&mut out).await {
                    Ok(n) => n,
                    Err(error) => {
                        return Err(inner
                            .finish_io_error(
                                IoDirection::Read,
                                error,
                                IoErrorDelivery::PassiveCurrent,
                            )
                            .0);
                    }
                };
                if n == 0 {
                    return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent));
                }
                out.truncate(n);

                // Drain any further bytes already sitting in the socket buffer.
                // A zero-duration timeout polls the read once: ready bytes are
                // appended, a pending read (nothing more buffered) ends the
                // drain without waiting on the network.
                let mut chunk = vec![0u8; 4096];
                loop {
                    match tokio::time::timeout(std::time::Duration::ZERO, s.read(&mut chunk)).await
                    {
                        Ok(Ok(0)) => {
                            inner.finish_peer_eof(PeerEofDelivery::PassiveAfterData);
                            break;
                        }
                        Ok(Ok(m)) => out.extend_from_slice(&chunk[..m]),
                        Ok(Err(error)) => {
                            return Err(inner
                                .finish_io_error(
                                    IoDirection::Read,
                                    error,
                                    IoErrorDelivery::PassiveCurrent,
                                )
                                .0);
                        }
                        Err(_elapsed) => break,
                    }
                }
                inner.stats.record_recv(out.len());
                record_passive_port_body(inner, out.len());
                Ok(out)
            }
        }
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        )),
    }
}

/// Read exactly `length` bytes, holding partial progress in `recv_buf`.
///
/// A receive timeout or a killed caller drops this future mid-read. Bytes
/// already taken from the kernel stay in `recv_buf` for the next receive, as
/// they stay in OTP's driver input buffer (`tcp_recv_timeout` only resets
/// `i_remain`). The read half is taken before `recv_buf`, as in every passive
/// receive, so an active reader draining into the buffer never finds it locked.
async fn socket_recv_exact(inner: &SocketInner, length: usize) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    let mut rh = passive_read_half(inner).await?;
    let mut pending = inner.recv_buf.lock().await;
    let Some(s) = &mut *rh else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        ));
    };
    let mut chunk = vec![0u8; length.saturating_sub(pending.len()).min(64 * 1024)];
    while pending.len() < length {
        let want = (length - pending.len()).min(chunk.len());
        match s.read(&mut chunk[..want]).await {
            Ok(0) => return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent)),
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
            Err(error) => {
                return Err(inner
                    .finish_io_error(IoDirection::Read, error, IoErrorDelivery::PassiveCurrent)
                    .0);
            }
        }
    }
    let buf: Vec<u8> = pending.drain(..length).collect();
    inner.stats.record_recv(buf.len());
    record_passive_port_body(inner, buf.len());
    Ok(buf)
}

/// Lock the read half for a passive receive, waiting out active-reader
/// ownership after `{active, once | N}` exhausts its credit.
///
/// Both notifications are armed before the durable state checks. The
/// asynchronous read-half mutex is released before either wait, and the
/// terminal mutex is held only inside synchronous `preflight_io` calls.
async fn passive_read_half(
    inner: &SocketInner,
) -> Result<tokio::sync::MutexGuard<'_, Option<OwnedReadHalf>>, std::io::Error> {
    loop {
        let handed_off = inner.read_handoff.notified();
        tokio::pin!(handed_off);
        handed_off.as_mut().enable();
        let terminal = inner.shutdown.notified();
        tokio::pin!(terminal);
        terminal.as_mut().enable();

        let guard = inner.read_half.lock().await;
        inner.preflight_io(IoDirection::Read)?;
        if guard.is_some() {
            return Ok(guard);
        }
        drop(guard);

        // A terminal transition or close can land after the locked check but
        // before the select. Recheck the durable state after releasing the
        // async mutex; the armed notifications cover everything after it.
        inner.preflight_io(IoDirection::Read)?;
        if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(socket_closed_error());
        }

        tokio::select! {
            biased;
            () = &mut terminal => {},
            () = &mut handed_off => {},
        }
    }
}

/// Receive one framed packet under a `{packet, line | 1 | 2 | 4}` mode.
///
/// Resolves one complete frame from the per-socket leftover buffer
/// ([`SocketInner::recv_buf`]), reading more bytes from the socket only when the
/// buffer does not yet hold a full frame. Leftover bytes past the frame are
/// retained for the next call.
///
/// EOF semantics match OTP's framed driver path: a partial (incomplete) frame
/// left in the buffer when the peer closes is **discarded** and the call returns
/// `UnexpectedEof` (surfaced as `{error, closed}`), unlike raw mode which would
/// hand back the trailing partial bytes.
///
/// OTP: `tcp_remain`/`tcp_deliver` (`erts/emulator/drivers/common/inet_drv.c`)
/// and `gen_tcp:recv/2,3` with a non-raw `{packet, _}`.
pub async fn socket_recv_framed(
    inner: &SocketInner,
    mode: FrameMode,
) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    // Read the current line delimiter. Must be done before the lock guard is
    // held across awaits (mutex load is sync and instant).
    let delim = inner.with_soft_opts(|opts| opts.line_delimiter);

    // Fast path: a complete frame is already buffered from a prior read. The
    // buffer lock is released before waiting for the read half; see below.
    {
        let mut leftover = inner.recv_buf.lock().await;
        inner.preflight_io(IoDirection::Read)?;
        let packet_size = inner.with_soft_opts(|opts| opts.packet_size);
        match extract_received_frame(inner, &mut leftover, &mode, delim, packet_size) {
            Ok(Some(frame)) => {
                record_passive_port_body(inner, frame.len());
                return Ok(frame);
            }
            Ok(None) => {}
            Err(FrameError::PacketTooLarge) => {
                leftover.clear();
                drop(leftover);
                return Err(finish_oversized_passive_read(inner).await);
            }
        }
    }

    // Take the read half BEFORE the buffer: while this call waits for the half
    // an active reader may own it, and a reader draining into a buffer this
    // call held would find the lock taken. The half held, no reader runs.
    let mut rh = passive_read_half(inner).await?;
    let mut leftover = inner.recv_buf.lock().await;
    let s = rh
        .as_mut()
        .expect("passive read-half handoff returned without ownership");

    let mut chunk = vec![0u8; 4096];
    loop {
        let packet_size = inner.with_soft_opts(|opts| opts.packet_size);
        match extract_received_frame(inner, &mut leftover, &mode, delim, packet_size) {
            Ok(Some(frame)) => {
                record_passive_port_body(inner, frame.len());
                return Ok(frame);
            }
            Ok(None) => {}
            Err(FrameError::PacketTooLarge) => {
                leftover.clear();
                let error = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
                *rh = None;
                if inner
                    .exit_on_close
                    .load(std::sync::atomic::Ordering::Relaxed)
                    != 0
                {
                    let _ = inner.write_half.lock().await.take();
                }
                return Err(error);
            }
        }
        let n = match s.read(&mut chunk).await {
            Ok(n) => n,
            Err(error) => {
                return Err(inner
                    .finish_io_error(IoDirection::Read, error, IoErrorDelivery::PassiveCurrent)
                    .0);
            }
        };
        if n == 0 {
            // Peer closed. A partial frame is discarded (OTP returns {error,
            // closed} rather than the trailing bytes).
            leftover.clear();
            return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent));
        }
        leftover.extend_from_slice(&chunk[..n]);
    }
}

/// Close the read side after an oversized or malformed frame was found while
/// no read half is held, and return the `emsgsize` error for the caller.
async fn finish_oversized_passive_read(inner: &SocketInner) -> std::io::Error {
    let error = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
    let mut rh = inner.read_half.lock().await;
    *rh = None;
    drop(rh);
    if inner
        .exit_on_close
        .load(std::sync::atomic::Ordering::Relaxed)
        != 0
    {
        let _ = inner.write_half.lock().await.take();
    }
    error
}

fn packet_too_large_error() -> std::io::Error {
    #[cfg(unix)]
    return std::io::Error::from_raw_os_error(libc::EMSGSIZE);

    #[cfg(not(unix))]
    std::io::Error::new(std::io::ErrorKind::InvalidData, "packet too large")
}

/// Receive and parse one HTTP line under `{packet, http | http_bin}`.
///
/// Reads one line from the per-socket leftover buffer (refilling from the
/// socket as needed), then parses it with [`crate::http_parser::parse_line`]
/// against the per-socket HTTP state ([`SocketInner::http_state`]). The state
/// advances start-line -> header and resets to start-line at end-of-headers,
/// mirroring OTP's `statep`. On a malformed line the parser yields an
/// `HttpParsed::Error` (the `{http_error, Line}` shape) -- this is a normal
/// successful `recv` result, NOT an `Err`.
///
/// EOF with no complete line buffered returns `UnexpectedEof` (=> `{error,
/// closed}`), matching the framed-recv EOF contract.
///
/// OTP: `packet_parse_http` (`erts/emulator/beam/packet_parser.c`) driven by
/// `tcp_deliver` for a `{packet, http*}` descriptor.
pub(crate) async fn socket_recv_http(
    inner: &SocketInner,
) -> Result<crate::http_parser::HttpParsed, std::io::Error> {
    use crate::http_parser::{HttpState, parse_line};
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncReadExt;

    // HTTP always splits on '\n' regardless of the socket's line_delimiter.
    let http = FrameMode::Http { binary: false };

    // Fast path: a complete line is already buffered. The buffer lock is
    // released before waiting for the read half; see `socket_recv_framed`.
    let buffered = {
        let mut leftover = inner.recv_buf.lock().await;
        inner.preflight_io(IoDirection::Read)?;
        let packet_size = inner.with_soft_opts(|opts| opts.packet_size);
        match extract_received_frame(inner, &mut leftover, &http, b'\n', packet_size) {
            Ok(line) => line,
            Err(FrameError::PacketTooLarge) => {
                leftover.clear();
                drop(leftover);
                return Err(finish_oversized_passive_read(inner).await);
            }
        }
    };
    let line = match buffered {
        Some(line) => line,
        None => {
            let mut rh = passive_read_half(inner).await?;
            let mut leftover = inner.recv_buf.lock().await;
            let s = rh
                .as_mut()
                .expect("passive HTTP read-half handoff returned without ownership");
            let mut chunk = vec![0u8; 4096];
            loop {
                let packet_size = inner.with_soft_opts(|opts| opts.packet_size);
                match extract_received_frame(inner, &mut leftover, &http, b'\n', packet_size) {
                    Ok(Some(line)) => break line,
                    Ok(None) => {}
                    Err(FrameError::PacketTooLarge) => {
                        leftover.clear();
                        let error = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
                        *rh = None;
                        if inner.exit_on_close.load(Ordering::Relaxed) != 0 {
                            let _ = inner.write_half.lock().await.take();
                        }
                        return Err(error);
                    }
                }
                let n = match s.read(&mut chunk).await {
                    Ok(n) => n,
                    Err(error) => {
                        return Err(inner
                            .finish_io_error(
                                IoDirection::Read,
                                error,
                                IoErrorDelivery::PassiveCurrent,
                            )
                            .0);
                    }
                };
                if n == 0 {
                    // Peer closed mid-line: discard the partial, return closed.
                    leftover.clear();
                    return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent));
                }
                leftover.extend_from_slice(&chunk[..n]);
            }
        }
    };

    record_passive_port_body(inner, line.len());
    let state = match inner.http_state.load(Ordering::Relaxed) {
        0 => HttpState::StartLine,
        _ => HttpState::Header,
    };
    let (parsed, next) = parse_line(&line, state);
    let next_byte = match next {
        HttpState::StartLine => 0,
        HttpState::Header => 1,
    };
    inner.http_state.store(next_byte, Ordering::Relaxed);
    Ok(parsed)
}

/// Close a socket synchronously via a cloned `SocketInner` handle.
///
/// Signals the active-mode reader task to stop. The read half drops when the
/// reader task exits (it owns the half directly after `spawn_socket_reader`
/// takes it out of the `Option`), or when the last `Arc` clone of the
/// `SocketInner` releases (passive mode -- no reader task). The write half
/// drops with the last `Arc` clone after the resource table entry is removed.
///
/// This is synchronous (no `.await`). The actual fd close is deferred to
/// the drop of the last `SocketInner` clone, which happens immediately after
/// `gen_tcp:close/1` removes the resource table entry.
///
/// OTP: `gen_tcp:close/1`.
pub fn socket_close(inner: &SocketInner) {
    // OTP: a close with `{linger, {true, 0}}` resets the connection and drops
    // the queue (`inet_drv.c` `tcp_inet_close`/`inet_stop`), so it too must
    // reach a writer parked on a silent peer.
    let abortive = !inner.socket_fd.prebound() && inner.socket_fd.abortive();
    if abortive {
        inner
            .discard_output
            .store(true, std::sync::atomic::Ordering::Release);
    }
    signal_socket_closed(inner);
}

fn signal_socket_closed(inner: &SocketInner) {
    // Set the durable state BEFORE broadcasting: a waiter that registers after
    // the notification reads the flag instead, so no order of the two loses the
    // close. See `SocketInner::closed`.
    inner
        .closed
        .store(true, std::sync::atomic::Ordering::Release);
    // Wake the active-mode reader AND any passive `gen_tcp:recv/2,3` parked on
    // this descriptor. A receive parked here would otherwise sit on an fd no
    // BEAM process can reach again, where OTP answers `{error, closed}`.
    inner.shutdown.notify_waiters();
    // The halves drop when the last Arc clone of SocketInner releases after
    // the resource table entry is removed by the caller.
}

pub(crate) fn retain_output_incidents(
    first: std::thread::Result<()>,
    second: std::thread::Result<()>,
) {
    match (first, second) {
        (Ok(()), Ok(())) => {}
        (Err(incident), Ok(())) | (Ok(()), Err(incident)) => std::panic::resume_unwind(incident),
        (Err(incident), Err(secondary)) => {
            if let Err(retirement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(secondary)))
            {
                std::mem::forget(retirement);
            }
            std::panic::resume_unwind(incident);
        }
    }
}

/// Original timeout callback effects, published after its bank marks input clear.
#[doc(hidden)]
pub struct ClassicTcpSendTimeoutCompletion {
    cleared_input: bool,
    drain: Option<PendingOutputDrain>,
    buffered: Option<tokio::sync::OwnedMutexGuard<Vec<u8>>>,
    terminal: Option<crate::socket_descriptor::OwnedDescriptorRetirement>,
    failure: Option<(
        dreamvm_resources::socket_delivery::PreparedSocketNotice,
        bool,
        bool,
    )>,
}

impl ClassicTcpSendTimeoutCompletion {
    /// Whether the actual callback discarded the bank's retained raw input.
    #[must_use]
    pub fn cleared_input(&self) -> bool {
        self.cleared_input
    }

    /// Publish each original callback effect independently outside its loans.
    ///
    /// # Panics
    /// Resumes the first incident after all original effects are attempted.
    pub fn finish(mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        // The bank marks its retained event before these effects. Empty all
        // custody first so Drop cannot repeat it after a publication incident.
        let buffered = self.buffered.take();
        let drain = self.drain.take();
        let terminal = self.terminal.take();
        let failure = self.failure.take();
        let unlocked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(buffered)));
        let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(drain) = drain {
                drain.finish();
            }
        }));
        let closed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(terminal) = terminal {
                terminal.finish();
            }
        }));
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some((notice, emit_closed, exit)) = failure {
                notice.commit_driver_failure(None, emit_closed, exit);
            }
        }));
        let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            retain_output_incidents(unlocked, reply)
        }));
        let close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            retain_output_incidents(closed, failed)
        }));
        retain_output_incidents(reply, close);
    }
}

impl Drop for ClassicTcpSendTimeoutCompletion {
    fn drop(&mut self) {
        self.flush();
    }
}

pub(crate) fn send_timeout_closes(inner: &SocketInner) -> bool {
    inner
        .soft_opts
        .lock()
        .expect("soft options mutex poisoned")
        .send_timeout_close
        != 0
}

// The original bank selects the actual timer before this synchronous commit.
// The caller lends its buffer without effects before selection and only this
// qualifying callback clears it. No history, role or selection loan awaits.
pub(crate) fn prepare_send_timeout(
    inner: &SocketInner,
    timeout: crate::ClassicTcpSendTimeout,
    mut buffered: Option<tokio::sync::OwnedMutexGuard<Vec<u8>>>,
) -> ClassicTcpSendTimeoutCompletion {
    let crate::ClassicTcpSendTimeout {
        failure,
        replacement,
    } = timeout;
    let mut history = inner
        .stats
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    history.output_busy = false;
    history.status_busy = false;
    let reply = inner
        .tcp_callback
        .take_caller()
        .map(|notice| (notice, Err(erly_symbols::Atom::known("timeout"))));
    let close = send_timeout_closes(inner);
    let (mut drain, terminal, disposition) = if close {
        buffered
            .as_mut()
            .expect("current timeout-close lends its original input buffer")
            .clear();
        let role = inner.role.lock().expect("TCP role mutex poisoned");
        let mut clear = PreparedSocketOutputClear {
            stats: Arc::clone(&inner.stats),
            socket: Arc::clone(&inner.socket_fd),
            original: Arc::clone(&history.output_cohort),
            next: Some(replacement),
        };
        let mut drain = clear.commit_locked(&mut history);
        drain.descriptor_wakes = [
            inner.socket_fd.set_read_interest(false, false),
            inner.socket_fd.withdraw_write_interest(),
        ];
        let active = inner
            .active_budget
            .load(std::sync::atomic::Ordering::SeqCst)
            != 0;
        let exit = inner
            .exit_on_close
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0;
        let terminal = inner.socket_fd.retire_owned();
        drop(role);
        let emit_closed = active && inner.tcp_callback.claim_closed_notice();
        (
            drain,
            terminal,
            Some((failure, emit_closed, active && exit)),
        )
    } else {
        (PendingOutputDrain::default(), None, None)
    };
    drain.reply = reply;
    if drain.wake.is_none() {
        drain.wake = Some(Arc::clone(&history.output_cohort));
    }
    drop(history);
    ClassicTcpSendTimeoutCompletion {
        cleared_input: close,
        drain: Some(drain),
        buffered,
        terminal,
        failure: disposition,
    }
}

/// Close the canonical TCP Port using its original driver flush disposition.
///
/// Old descriptor registrations retained by FDOPEN do not themselves authorize
/// flushing. The history loan fences revocation against a ready queued syscall.
/// Native Resource close retains its separate completion contract.
pub(crate) fn socket_close_classic(inner: &SocketInner, force_discard: bool) {
    let clear = PreparedSocketOutputClear::prepare(inner);
    signal_socket_closed(inner);
    clear.clear_if(|socket| {
        force_discard || !socket.has_write_interest() || inner.tcp_callback.linger_zero()
    });
}

// Runtime teardown cancels accepted output without replaying the close callback.
// Ordinary graceful close instead retains its original cohort until it drains.
pub(crate) fn stop_output_flush(inner: &SocketInner) {
    if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
        PreparedSocketOutputClear::prepare(inner).clear();
    }
}

// Register the existing Home under the same loan as the last output debit.
// The source is already closed; this is completion custody, not new admission.
pub(crate) fn retain_output_flush_notify(
    inner: &SocketInner,
    notify: &Arc<tokio::sync::Notify>,
) -> bool {
    let mut history = inner
        .stats
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !inner.closed.load(std::sync::atomic::Ordering::Acquire)
        || inner.stats.pending_output_bytes() == 0
    {
        return false;
    }
    assert!(
        history.closing_notify.is_none(),
        "one original Closing handoff"
    );
    history.closing_notify = Some(Arc::clone(notify));
    true
}

/// Close a socket and discard any output still queued behind a stalled peer.
///
/// OTP: `tcp_inet_send_timeout` with `send_timeout_close` calls
/// `tcp_desc_close`, which closes the descriptor and drops the queue.
pub fn socket_close_discarding(inner: &SocketInner) {
    inner
        .discard_output
        .store(true, std::sync::atomic::Ordering::Release);
    socket_close(inner);
}

/// Resolve once a close has asked for queued output to be dropped.
async fn output_discarded(inner: &SocketInner) {
    loop {
        let closed = inner.shutdown.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if inner.closed.load(std::sync::atomic::Ordering::Acquire)
            && inner
                .discard_output
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        closed.await;
    }
}

/// The error a closed socket reports to a receive, in flight or not.
///
/// `UnexpectedEof` is what [`crate::classic_error::classic_error_name`] maps to the atom
/// `closed`, which is what OTP's `gen_tcp:recv/2,3` answers on a socket closed
/// under it.
pub(crate) fn socket_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "socket is closed")
}

/// Resolve once this socket has been explicitly closed, immediately if it
/// already has.
///
/// The arm-then-check discipline [`SocketInner::closed`] describes, in one
/// place so every waiter inherits it: register interest in the broadcast
/// first, then read the durable flag. A close that lands before the arm is
/// seen through the flag; one that lands after is seen through the broadcast.
///
/// The notification also wakes I/O after a terminal read transition. Such a
/// wake does not mean `gen_tcp:close/1` ran, so this future re-arms until the
/// durable explicit-close flag is set. Held by a `select!` arm rather than
/// polled, so a receive parked on a descriptor nobody will ever write to still
/// ends when the socket is closed.
pub async fn socket_closed_signal(inner: &SocketInner) {
    loop {
        let closed = inner.shutdown.notified();
        tokio::pin!(closed);
        // `notify_waiters` only reaches waiters already registered when it runs.
        closed.as_mut().enable();
        if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        closed.await;
    }
}

/// Half-close a socket via the shared descriptor kept for socket options.
///
/// OTP: `prim_inet:shutdown/2` maps `read`, `write`, and `read_write` to the
/// platform `shutdown(2)` operation. We keep the Tokio halves in place so
/// later reads or writes observe the OS-level half-close result.
/// Original immediate driver shutdown law, including its error-only WR flag.
pub(crate) fn socket_shutdown_driver_immediate(
    inner: &SocketInner,
    how: std::net::Shutdown,
) -> std::io::Result<()> {
    let result = socket_shutdown(inner, how);
    if result.is_err() && how != std::net::Shutdown::Read {
        inner
            .io_terminal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown_wr_done = true;
    }
    result
}

pub fn socket_shutdown(inner: &SocketInner, how: std::net::Shutdown) -> std::io::Result<()> {
    let result = inner.socket_fd.shutdown(how);

    if matches!(how, std::net::Shutdown::Read | std::net::Shutdown::Both) {
        // Broadcast for the same reason `socket_close` does. No durable flag
        // here: `shutdown(2)` on the read side makes the kernel return EOF, so
        // a receive that arrives later ends on its own and must keep reporting
        // EOF rather than the closed state of a socket that is still open.
        inner.shutdown.notify_waiters();
    }

    result
}

impl std::error::Error for ClassicSendfileWorkerUnavailable {}

#[cfg(test)]
mod tests;

/// `inet_drv.c` never reports `EAGAIN`/`EWOULDBLOCK` to the socket owner
/// (`tcp_inet_input` answers 0 and stays armed; `tcp_sendv` and accept do the
/// same) and retries `EINTR` on send. These drive the retry seam with injected
/// errors, so nothing reaches the classifier that names `{tcp_error, S, Reason}`.
#[cfg(test)]
mod transient_io_tests;
