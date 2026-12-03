//! Multi-stream `QuicDistConnection` runtime engine and `AsyncAdapter`
//! implementation.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::tokio::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
use crate::{
    AsyncAdapter, AtomCacheStats, Connection, DFlag, DFlags, DistError, DistEvent, DistMessage,
    EnqueueError, NodeDownReason, PeerInfo,
};
use ::tokio::sync::{mpsc, oneshot};
use ::tokio::task::{AbortHandle, JoinHandle};
use ::tokio::time;
use erly_symbols::NodeName;
use rustls::pki_types::CertificateDer;

use crate::tokio::quic::error::QuicDistError;
use crate::tokio::quic::lane::{
    APP_ERR_NORMAL_CLOSE, APP_ERR_PROTOCOL, BULK_TICKET_FRAME_LEN, BulkTransferToken, ETF_VERSION,
    QuicFrameClass, STREAM_CLASS_BULK, STREAM_CLASS_CAUSAL, STREAM_CLASS_RAW_BULK,
    STREAM_CLASS_RAW_CAUSAL, SenderKey, TAG_CTRL_EPOCH_ACK, TAG_CTRL_EPOCH_SYNC, TAG_CTRL_GOAWAY,
    causal_lane_for, causal_lane_for_sender, decode_bulk_ticket_body, encode_bulk_ticket_frame,
    encode_ctrl_epoch_frame, encode_ctrl_goaway_frame, estimated_payload_bytes,
};

const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;
const BULK_READ_CHUNK: usize = 64 * 1024;
const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;
const MAX_INFLIGHT_BULK_RENDEZVOUS: usize = 256;
const MAX_DEADLINE_HORIZON: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 10);

fn saturating_deadline(base: Instant, delta: Duration) -> Instant {
    base.checked_add(delta)
        .unwrap_or_else(|| base + MAX_DEADLINE_HORIZON)
}

fn saturating_tokio_deadline(base: time::Instant, delta: Duration) -> time::Instant {
    base.checked_add(delta)
        .unwrap_or_else(|| base + MAX_DEADLINE_HORIZON)
}

async fn await_close_barriers(
    outbound_lanes: &mut [Option<OutboundLaneSlot>],
    outbound_raw_lanes: &mut [Option<RawOutboundLaneSlot>],
    ctrl_tx: &mpsc::UnboundedSender<ControlWriteCmd>,
    timeout: Duration,
) {
    let close_deadline = saturating_tokio_deadline(time::Instant::now(), timeout);
    let mut lane_finish_rxs = Vec::new();
    for slot in outbound_lanes.iter_mut().flatten() {
        let (tx, rx) = oneshot::channel();
        if slot.tx.send(LaneWriteCmd::Finish(tx)).is_ok() {
            lane_finish_rxs.push(rx);
        }
    }
    for slot in outbound_raw_lanes.iter_mut().flatten() {
        let (tx, rx) = oneshot::channel();
        if slot.tx.send(LaneWriteCmd::Finish(tx)).is_ok() {
            lane_finish_rxs.push(rx);
        }
    }
    let (goaway_tx, goaway_rx) = oneshot::channel();
    let goaway_rx = ctrl_tx
        .send(ControlWriteCmd::Goaway(goaway_tx))
        .ok()
        .map(|()| goaway_rx);
    let _ = time::timeout_at(close_deadline, async move {
        for rx in lane_finish_rxs {
            let _ = rx.await;
        }
        if let Some(rx) = goaway_rx {
            let _ = rx.await;
        }
    })
    .await;
}

/// Connection-level custody bound on completed ingress awaiting the caller.
///
/// The control reader, causal lane readers, and bulk completers all publish
/// decoded events into this channel and resume reading independently of the
/// caller's polling cadence. Without a bound, the channel retains completed
/// events proportional to the peer's send rate rather than the caller's
/// consumption rate, defeating the bulk byte budget's purpose as a memory
/// bound. At capacity, workers park on publish until the caller polls, which
/// backs QUIC flow control up to the peer; terminal
/// [`InboundSignal::TransportClosed`] notifications preserve their position
/// in the same bounded queue, and a caller that stops polling loses them
/// only when the connection itself is dropped (worker tasks are aborted).
/// Per-event size is separately capped by `MAX_FRAME_LEN`.
const INBOUND_SIGNAL_CAPACITY: usize = 256;

/// Cumulative statistics for a [`QuicDistConnection`].
#[derive(Debug, Clone)]
pub struct QuicDistStats {
    /// Standard distribution connection byte, message, and tick counters.
    pub inner: DistConnectionStats,
    /// Number of outbound causal lanes (`0..L`) opened so far.
    pub active_outbound_lanes: usize,
    /// Number of inbound causal lanes (`0..L`) opened by the peer so far.
    pub active_inbound_lanes: usize,
    /// Number of `>= bulk_threshold_bytes` messages offloaded onto ephemeral
    /// bulk QUIC streams.
    pub bulk_transfers_sent: u64,
    /// Number of inbound ephemeral bulk streams reassembled and delivered.
    pub bulk_transfers_received: u64,
    /// Number of Stream Class 0 epoch barriers acknowledged by the peer.
    pub control_epochs_acked: u64,
    /// Whether this connection resumed a cached TLS 1.3 session ticket (`1-RTT`).
    ///
    /// Initiator connections report an inferred TLS resumption flag based on
    /// ticket retrievals observed during the handshake rather than reading TLS
    /// internals directly. Acceptor connections always report `false` because
    /// Quinn does not expose server-side TLS resumption metadata.
    pub session_resumed: bool,
    /// Whether the server accepted the initiator's `send_name` as `0-RTT`
    /// early data.
    ///
    /// Early data is attempted when `allow_0rtt_handshake` is enabled and
    /// `0-RTT` state is available; acceptor connections always report `false`
    /// because Quinn does not expose server-side `0-RTT` acceptance metadata.
    pub used_0rtt_handshake: bool,
    /// Current remote UDP socket address observed by QUIC (reflects NAT / port
    /// rebinding).
    pub remote_address: SocketAddr,
}

/// Inbound item delivered by [`QuicDistConnection::poll_frames_with_timeout`].
#[derive(Debug)]
pub enum QuicInboundFrame {
    /// Decoded distribution event (Stream 0 ticks / close, or Stream Class 1/2
    /// `DistMessage` streams).
    Dist(DistEvent),
    /// Zero-AST raw frame carried on Stream Class 3/4 with its authenticated
    /// wire [`QuicFrameClass`].
    Raw {
        /// Causal lane index (`0..L`) on which this frame arrived.
        lane: u8,
        /// Authenticated wire frame class (`Dist` vs `Hub`).
        class: QuicFrameClass,
        /// Raw frame body bytes (excluding the 4-byte length prefix and 1-byte
        /// class tag).
        body: Vec<u8>,
    },
}

/// Error returned by [`QuicDistConnection::enqueue_raw_frame`].
#[derive(Debug)]
pub enum RawEnqueueError {
    /// Global or per-lane write buffer watermark reached; returns `body`
    /// intact without mutating transport state.
    BufferFull {
        /// The rejected frame body bytes.
        body: Vec<u8>,
        /// Pending write bytes that triggered backpressure.
        pending_bytes: usize,
    },
    /// Fatal transport or protocol error.
    Fatal(QuicDistError),
}

enum InboundSignal {
    Event {
        evt: DistEvent,
    },
    RawFrame {
        lane: u8,
        class: QuicFrameClass,
        body: Vec<u8>,
    },
    ControlEpochAck(u64),
    PeerGoaway,
    TransportClosed {
        reason: NodeDownReason,
        fatal_err: Option<QuicDistError>,
    },
}

enum ControlWriteCmd {
    Tick,
    EpochSync(u64),
    EpochAck(u64),
    Goaway(oneshot::Sender<()>),
}

enum LaneWriteCmd {
    Frame {
        bytes: Vec<u8>,
        done: Option<oneshot::Sender<Result<(), QuicDistError>>>,
    },
    Finish(oneshot::Sender<()>),
}

struct OutboundLaneSlot {
    encoder: Connection,
    tx: mpsc::UnboundedSender<LaneWriteCmd>,
}

struct RawOutboundLaneSlot {
    tx: mpsc::UnboundedSender<LaneWriteCmd>,
}

struct TaskRegistry {
    handles: Mutex<Vec<AbortHandle>>,
}

impl TaskRegistry {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            handles: Mutex::new(Vec::new()),
        })
    }

    fn register(&self, handle: AbortHandle) {
        let mut guard = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|h| !h.is_finished());
        guard.push(handle);
    }

    fn abort_all(&self) {
        let mut guard = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for handle in guard.drain(..) {
            handle.abort();
        }
    }
}

enum BulkPayload {
    Dist(DistEvent),
    Raw {
        class: QuicFrameClass,
        body: Vec<u8>,
    },
}

enum BulkSlotEntry {
    Ready {
        lane: u8,
        outcome: Result<BulkPayload, DistError>,
        reserved_bytes: usize,
    },
    Waiting {
        lane: u8,
        waiter: oneshot::Sender<Result<BulkPayload, DistError>>,
    },
}

enum BulkWaitOutcome {
    Ready(Result<BulkPayload, DistError>),
    Closed,
    ProtocolViolation(&'static str),
}

struct BulkRendezvousInner {
    closed: bool,
    inflight_bytes: usize,
    slots: HashMap<BulkTransferToken, BulkSlotEntry>,
}

/// Thread-safe rendezvous table pairing Stream Class 2 ephemeral bulk streams
/// with their `16 B` [`BulkTransferToken`] tickets on Stream Class 1 causal
/// lanes, enforcing a connection-wide `max_inflight_bytes` received-frame byte
/// budget (`4`-byte length prefix plus body bytes) across active bulk reads
/// and unclaimed `Ready` entries.
struct BulkRendezvous {
    max_inflight_bytes: usize,
    inner: Mutex<BulkRendezvousInner>,
}

struct BulkByteLease {
    rendezvous: Arc<BulkRendezvous>,
    reserved: usize,
}

#[derive(Debug)]
enum BulkReserveErr {
    Closed,
    BudgetExceeded(&'static str),
}

impl BulkByteLease {
    fn new(rendezvous: Arc<BulkRendezvous>) -> Self {
        Self {
            rendezvous,
            reserved: 0,
        }
    }

    fn try_grow(&mut self, add: usize) -> Result<(), BulkReserveErr> {
        let mut guard = self
            .rendezvous
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            return Err(BulkReserveErr::Closed);
        }
        let next = guard
            .inflight_bytes
            .checked_add(add)
            .filter(|&n| n <= self.rendezvous.max_inflight_bytes)
            .ok_or(BulkReserveErr::BudgetExceeded(
                "inbound ephemeral bulk byte budget exceeded",
            ))?;
        guard.inflight_bytes = next;
        self.reserved += add;
        Ok(())
    }

    fn take(&mut self) -> usize {
        std::mem::replace(&mut self.reserved, 0)
    }
}

impl Drop for BulkByteLease {
    fn drop(&mut self) {
        if self.reserved > 0 {
            let mut guard = self
                .rendezvous
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.inflight_bytes = guard.inflight_bytes.saturating_sub(self.reserved);
        }
    }
}

impl BulkRendezvous {
    fn new(max_inflight_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            max_inflight_bytes,
            inner: Mutex::new(BulkRendezvousInner {
                closed: false,
                inflight_bytes: 0,
                slots: HashMap::new(),
            }),
        })
    }

    fn close_all(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        guard.inflight_bytes = 0;
        guard.slots.clear();
    }

    fn complete(
        &self,
        token: BulkTransferToken,
        lane: u8,
        outcome: Result<BulkPayload, DistError>,
        mut lease: BulkByteLease,
    ) -> Result<(), &'static str> {
        let reserved_bytes = lease.take();
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            guard.inflight_bytes = guard.inflight_bytes.saturating_sub(reserved_bytes);
            return Ok(());
        }
        match guard.slots.remove(&token) {
            Some(BulkSlotEntry::Waiting {
                lane: waiting_lane,
                waiter,
            }) => {
                if waiting_lane != lane {
                    guard.closed = true;
                    guard.inflight_bytes = 0;
                    guard.slots.clear();
                    return Err("bulk stream lane does not match causal ticket lane");
                }
                guard.inflight_bytes = guard.inflight_bytes.saturating_sub(reserved_bytes);
                let _ = waiter.send(outcome);
                Ok(())
            }
            Some(BulkSlotEntry::Ready { .. }) => {
                guard.closed = true;
                guard.inflight_bytes = 0;
                guard.slots.clear();
                Err("duplicate BulkTransferToken on inbound ephemeral bulk stream")
            }
            None => {
                if guard.slots.len() >= MAX_INFLIGHT_BULK_RENDEZVOUS {
                    guard.closed = true;
                    guard.inflight_bytes = 0;
                    guard.slots.clear();
                    return Err("inbound unclaimed BulkTransferToken cap exceeded");
                }
                guard.slots.insert(
                    token,
                    BulkSlotEntry::Ready {
                        lane,
                        outcome,
                        reserved_bytes,
                    },
                );
                Ok(())
            }
        }
    }

    async fn take_or_wait(&self, token: BulkTransferToken, lane: u8) -> BulkWaitOutcome {
        let rx = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.closed {
                return BulkWaitOutcome::Closed;
            }
            match guard.slots.remove(&token) {
                Some(BulkSlotEntry::Ready {
                    lane: ready_lane,
                    outcome,
                    reserved_bytes,
                }) => {
                    if ready_lane != lane {
                        guard.closed = true;
                        guard.inflight_bytes = 0;
                        guard.slots.clear();
                        return BulkWaitOutcome::ProtocolViolation(
                            "causal ticket lane does not match bulk stream lane",
                        );
                    }
                    guard.inflight_bytes = guard.inflight_bytes.saturating_sub(reserved_bytes);
                    return BulkWaitOutcome::Ready(outcome);
                }
                Some(BulkSlotEntry::Waiting { .. }) => {
                    guard.closed = true;
                    guard.inflight_bytes = 0;
                    guard.slots.clear();
                    return BulkWaitOutcome::ProtocolViolation(
                        "duplicate BulkTransferToken on inbound causal lane",
                    );
                }
                None => {
                    let (tx, rx) = oneshot::channel();
                    guard
                        .slots
                        .insert(token, BulkSlotEntry::Waiting { lane, waiter: tx });
                    rx
                }
            }
        };
        match rx.await {
            Ok(outcome) => BulkWaitOutcome::Ready(outcome),
            Err(_) => BulkWaitOutcome::Closed,
        }
    }
}

struct FatalCloseState {
    recorded: bool,
    reason: Option<NodeDownReason>,
    write_error: Option<QuicDistError>,
}

struct SharedMetrics {
    connected_at: Instant,
    last_rx_nanos: AtomicU64,
    pending_write_bytes: AtomicUsize,
    lane_pending_write_bytes: Vec<AtomicUsize>,
    flushed_since_last_check: AtomicUsize,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    active_inbound_lanes: AtomicUsize,
    bulk_transfers_received: AtomicU64,
    fatal_transport_closed: AtomicBool,
    fatal_state: Mutex<FatalCloseState>,
}

impl SharedMetrics {
    fn new(now: Instant, initial_rx_bytes: u64, causal_lanes: usize) -> Self {
        let mut lane_pending = Vec::with_capacity(causal_lanes);
        lane_pending.resize_with(causal_lanes, || AtomicUsize::new(0));
        Self {
            connected_at: now,
            last_rx_nanos: AtomicU64::new(0),
            pending_write_bytes: AtomicUsize::new(0),
            lane_pending_write_bytes: lane_pending,
            flushed_since_last_check: AtomicUsize::new(0),
            bytes_sent: AtomicU64::new(0),
            bytes_received: AtomicU64::new(initial_rx_bytes),
            active_inbound_lanes: AtomicUsize::new(0),
            bulk_transfers_received: AtomicU64::new(0),
            fatal_transport_closed: AtomicBool::new(false),
            fatal_state: Mutex::new(FatalCloseState {
                recorded: false,
                reason: None,
                write_error: None,
            }),
        }
    }

    fn record_rx_bytes(&self, bytes: u64) {
        self.bytes_received.fetch_add(bytes, Ordering::AcqRel);
        let nanos = self
            .connected_at
            .elapsed()
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        self.last_rx_nanos.fetch_max(nanos, Ordering::AcqRel);
    }

    fn last_rx_at(&self) -> Instant {
        self.connected_at + Duration::from_nanos(self.last_rx_nanos.load(Ordering::Acquire))
    }

    fn add_lane_pending(&self, lane: usize, bytes: usize) {
        self.pending_write_bytes.fetch_add(bytes, Ordering::AcqRel);
        if let Some(slot) = self.lane_pending_write_bytes.get(lane) {
            slot.fetch_add(bytes, Ordering::AcqRel);
        }
    }

    fn sub_lane_pending(&self, lane: usize, bytes: usize) {
        self.pending_write_bytes.fetch_sub(bytes, Ordering::AcqRel);
        if let Some(slot) = self.lane_pending_write_bytes.get(lane) {
            slot.fetch_sub(bytes, Ordering::AcqRel);
        }
    }

    fn lane_pending(&self, lane: usize) -> usize {
        self.lane_pending_write_bytes
            .get(lane)
            .map_or(0, |s| s.load(Ordering::Acquire))
    }

    fn record_transport_closed(&self, reason: NodeDownReason, fatal_err: Option<QuicDistError>) {
        {
            let mut guard = self
                .fatal_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.recorded {
                guard.recorded = true;
                guard.reason = Some(reason);
                guard.write_error = fatal_err;
            }
        }
        self.fatal_transport_closed.store(true, Ordering::Release);
    }

    fn take_close_reason(&self) -> NodeDownReason {
        self.fatal_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reason
            .take()
            .unwrap_or(NodeDownReason::ConnectionClosed)
    }

    fn take_fatal_write(&self) -> Option<QuicDistError> {
        self.fatal_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_error
            .take()
    }
}

/// Record a fatal transport closure in [`SharedMetrics`] first and notify the
/// bounded ingress channel without blocking.
///
/// Recording before `try_send` ensures a saturated ingress channel can never
/// deadlock a dying worker task and never drops the fatal reason or error:
/// `poll_with_timeout` observes `metrics.fatal_transport_closed` and drains
/// the stored reason and error even if the channel was full.
fn notify_transport_closed(
    metrics: &SharedMetrics,
    inbound_tx: &mpsc::Sender<InboundSignal>,
    reason: NodeDownReason,
    fatal_err: Option<QuicDistError>,
) {
    metrics.record_transport_closed(reason.clone(), fatal_err);
    let _ = inbound_tx.try_send(InboundSignal::TransportClosed {
        reason,
        fatal_err: None,
    });
}

type EpochWaiterMap = Arc<Mutex<HashMap<u64, Vec<oneshot::Sender<()>>>>>;

struct SyncEpochGuard {
    waiters: EpochWaiterMap,
    epoch: u64,
}

impl Drop for SyncEpochGuard {
    fn drop(&mut self) {
        self.waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.epoch);
    }
}

pub(crate) struct EstablishedQuicParams {
    pub(crate) quinn_conn: quinn::Connection,
    pub(crate) endpoint: quinn::Endpoint,
    pub(crate) owns_client_endpoint: bool,
    pub(crate) ctrl_send: quinn::SendStream,
    pub(crate) ctrl_recv: quinn::RecvStream,
    pub(crate) ctrl_unread: Vec<u8>,
    pub(crate) peer_info: PeerInfo,
    pub(crate) negotiated_flags: DFlags,
    pub(crate) local_node_name: NodeName,
    pub(crate) local_creation: u32,
    pub(crate) net_ticktime: Duration,
    pub(crate) tick_intensity: u32,
    pub(crate) tick_interval: Duration,
    pub(crate) max_pending_writes_bytes: usize,
    pub(crate) backpressure_warn_pct: u8,
    pub(crate) backpressure_recover_pct: u8,
    pub(crate) causal_lanes: usize,
    pub(crate) bulk_threshold_bytes: usize,
    pub(crate) max_inflight_bulk_bytes: usize,
    pub(crate) peer_cert: Option<CertificateDer<'static>>,
    pub(crate) session_resumed: bool,
    pub(crate) used_0rtt_handshake: bool,
}

/// An established multi-stream QUIC Erlang distribution connection
/// (`inet_quic_dist`) implementing [`crate::AsyncAdapter`].
///
/// Multiplexes traffic across Stream Class 0 (control & ticks), Stream Class 1
/// (`L` persistent unidirectional causal actor lanes), and Stream Class 2
/// (ephemeral unidirectional bulk payload streams bound by a `16 B`
/// [`BulkTransferToken`]).
pub struct QuicDistConnection {
    quinn_conn: quinn::Connection,
    endpoint: quinn::Endpoint,
    owns_client_endpoint: bool,
    peer_info: PeerInfo,
    negotiated_flags: DFlags,
    local_node_name: NodeName,
    local_creation: u32,
    net_ticktime: Duration,
    tick_intensity: u32,
    tick_interval: Duration,
    max_pending_writes_bytes: usize,
    backpressure_warn_pct: u8,
    backpressure_recover_pct: u8,
    backpressure_warned: bool,
    causal_lanes: usize,
    bulk_threshold_bytes: usize,
    max_inflight_bulk_bytes: usize,
    peer_cert: Option<CertificateDer<'static>>,
    session_resumed: bool,
    used_0rtt_handshake: bool,
    conn_nonce: u64,
    next_bulk_seq: u64,
    next_epoch_id: u64,
    control_epochs_acked: u64,
    pending_epoch_waiters: EpochWaiterMap,

    outbound_lanes: Vec<Option<OutboundLaneSlot>>,
    outbound_raw_lanes: Vec<Option<RawOutboundLaneSlot>>,
    bulk_encoder: Connection,
    raw_compat_decoder: Option<Connection>,
    ctrl_tx: mpsc::UnboundedSender<ControlWriteCmd>,
    inbound_rx: mpsc::Receiver<InboundSignal>,
    inbound_tx: mpsc::Sender<InboundSignal>,
    metrics: Arc<SharedMetrics>,
    rendezvous: Arc<BulkRendezvous>,
    task_registry: Arc<TaskRegistry>,

    event_queue: VecDeque<QuicInboundFrame>,
    lifecycle_queue: VecDeque<DistConnectionEvent>,
    closed_signaled: bool,
    post_close_failed: bool,
    messages_sent: u64,
    messages_received: u64,
    ticks_sent: u64,
    ticks_received: u64,
    bulk_transfers_sent: u64,
    last_tick_enqueued_at: Instant,
    last_read_at: Instant,
    not_responding_at: Instant,
    last_event_at: Option<Instant>,
    connected_at: Instant,
}

impl fmt::Debug for QuicDistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicDistConnection")
            .field("local", &self.local_node_name)
            .field("peer", &self.peer_info.name)
            .field("remote_address", &self.quinn_conn.remote_address())
            .field("causal_lanes", &self.causal_lanes)
            .field("bulk_threshold_bytes", &self.bulk_threshold_bytes)
            .field("session_resumed", &self.session_resumed)
            .finish_non_exhaustive()
    }
}

impl Drop for QuicDistConnection {
    fn drop(&mut self) {
        self.rendezvous.close_all();
        self.task_registry.abort_all();
        self.quinn_conn
            .close(quinn::VarInt::from_u32(APP_ERR_NORMAL_CLOSE), b"dropped");
    }
}

impl QuicDistConnection {
    pub(crate) fn spawn_established(params: EstablishedQuicParams) -> Result<Self, QuicDistError> {
        let now = Instant::now();
        // Validate the keepalive deadline's representability BEFORE any
        // worker task is registered: a sum that overflows `Instant` would
        // otherwise panic from inside a fully armed connection. The
        // configuration error surfaces to the connector instead.
        let not_responding_at =
            now.checked_add(params.net_ticktime)
                .ok_or(QuicDistError::InvalidConfig {
                    reason: "net_ticktime is too large to represent as a deadline instant",
                })?;
        let mut lifecycle_queue = VecDeque::new();
        lifecycle_queue.push_back(DistConnectionEvent::HandshakeBegin);
        lifecycle_queue.push_back(DistConnectionEvent::HandshakeComplete {
            peer: params.peer_info.name.clone(),
            peer_creation: params.peer_info.creation,
        });

        let bulk_flags = params
            .negotiated_flags
            .clear(DFlag::DistHdrAtomCache)
            .clear(DFlag::Fragments);
        let bulk_encoder =
            Connection::establish(bulk_flags, params.local_creation, params.peer_info.creation);

        let metrics = Arc::new(SharedMetrics::new(
            now,
            params.ctrl_unread.len() as u64,
            params.causal_lanes,
        ));

        let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_SIGNAL_CAPACITY);
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let rendezvous = BulkRendezvous::new(params.max_inflight_bulk_bytes);
        let task_registry = TaskRegistry::new();

        task_registry.register(
            spawn_control_writer_task(
                params.ctrl_send,
                ctrl_rx,
                Arc::clone(&metrics),
                inbound_tx.clone(),
            )
            .abort_handle(),
        );
        task_registry.register(
            spawn_control_reader_task(
                params.quinn_conn.clone(),
                params.ctrl_recv,
                params.ctrl_unread,
                ctrl_tx.clone(),
                Arc::clone(&metrics),
                inbound_tx.clone(),
            )
            .abort_handle(),
        );
        task_registry.register(
            spawn_uni_acceptor_task(
                params.quinn_conn.clone(),
                params.negotiated_flags,
                bulk_flags,
                params.local_creation,
                params.peer_info.creation,
                params.causal_lanes,
                Arc::clone(&rendezvous),
                Arc::clone(&task_registry),
                Arc::clone(&metrics),
                inbound_tx.clone(),
            )
            .abort_handle(),
        );

        let conn_nonce: u64 = rand::random();
        let mut outbound_lanes = Vec::with_capacity(params.causal_lanes);
        outbound_lanes.resize_with(params.causal_lanes, || None);
        let mut outbound_raw_lanes = Vec::with_capacity(params.causal_lanes);
        outbound_raw_lanes.resize_with(params.causal_lanes, || None);

        Ok(Self {
            quinn_conn: params.quinn_conn,
            endpoint: params.endpoint,
            owns_client_endpoint: params.owns_client_endpoint,
            peer_info: params.peer_info,
            negotiated_flags: params.negotiated_flags,
            local_node_name: params.local_node_name,
            local_creation: params.local_creation,
            net_ticktime: params.net_ticktime,
            tick_intensity: params.tick_intensity,
            tick_interval: params.tick_interval,
            max_pending_writes_bytes: params.max_pending_writes_bytes,
            backpressure_warn_pct: params.backpressure_warn_pct,
            backpressure_recover_pct: params.backpressure_recover_pct,
            backpressure_warned: false,
            causal_lanes: params.causal_lanes,
            bulk_threshold_bytes: params.bulk_threshold_bytes,
            max_inflight_bulk_bytes: params.max_inflight_bulk_bytes,
            peer_cert: params.peer_cert,
            session_resumed: params.session_resumed,
            used_0rtt_handshake: params.used_0rtt_handshake,
            conn_nonce,
            next_bulk_seq: 1,
            next_epoch_id: 1,
            control_epochs_acked: 0,
            pending_epoch_waiters: Arc::new(Mutex::new(HashMap::new())),
            outbound_lanes,
            outbound_raw_lanes,
            bulk_encoder,
            raw_compat_decoder: None,
            ctrl_tx,
            inbound_rx,
            inbound_tx,
            metrics,
            rendezvous,
            task_registry,
            event_queue: VecDeque::new(),
            lifecycle_queue,
            closed_signaled: false,
            post_close_failed: false,
            messages_sent: 0,
            messages_received: 0,
            ticks_sent: 0,
            ticks_received: 0,
            bulk_transfers_sent: 0,
            last_tick_enqueued_at: now,
            last_read_at: now,
            not_responding_at,
            last_event_at: None,
            connected_at: now,
        })
    }

    /// Validated peer identity established during the distribution handshake.
    #[must_use]
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Negotiated distribution capability flags.
    #[must_use]
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// Local node name for this connection.
    #[must_use]
    pub fn local_node_name(&self) -> &NodeName {
        &self.local_node_name
    }

    /// Local creation counter advertised in the handshake.
    #[must_use]
    pub fn local_creation(&self) -> u32 {
        self.local_creation
    }

    /// Configured `net_ticktime` dead-peer detection window.
    #[must_use]
    pub fn net_ticktime(&self) -> Duration {
        self.net_ticktime
    }

    /// Configured `tick_intensity` keepalive divisor.
    #[must_use]
    pub fn tick_intensity(&self) -> u32 {
        self.tick_intensity
    }

    /// Changes the keepalive timing of this live connection, as
    /// `net_kernel:set_net_ticktime/1` does for established connections: ticks
    /// follow `net_ticktime / tick_intensity`, and the dead-peer window restarts
    /// at the new `net_ticktime`.
    ///
    /// # Errors
    ///
    /// [`QuicDistError::InvalidConfig`], leaving the timing unchanged, for a
    /// value a new connection would also refuse: `tick_intensity` outside
    /// `4..=1000`, a tick interval below 1 ms, or an unrepresentable deadline.
    pub fn set_net_ticktime(
        &mut self,
        net_ticktime: Duration,
        tick_intensity: u32,
    ) -> Result<(), QuicDistError> {
        crate::tokio::quic::config::validate_tick_timing(net_ticktime, tick_intensity)?;
        self.net_ticktime = net_ticktime;
        self.tick_intensity = tick_intensity;
        self.tick_interval = net_ticktime / tick_intensity;
        self.not_responding_at = saturating_deadline(Instant::now(), net_ticktime);
        Ok(())
    }

    /// Configured number of persistent unidirectional causal actor lanes (`L`).
    #[must_use]
    pub fn lane_count(&self) -> usize {
        self.causal_lanes
    }

    /// Configured payload threshold (`bytes`) for Stream Class 2 ephemeral bulk offload.
    #[must_use]
    pub fn bulk_threshold_bytes(&self) -> usize {
        self.bulk_threshold_bytes
    }

    /// Configured connection-wide inbound byte budget for Stream Class 2 bulk streams.
    #[must_use]
    pub fn max_inflight_bulk_bytes(&self) -> usize {
        self.max_inflight_bulk_bytes
    }

    /// Current remote UDP socket address observed by QUIC (reflects NAT / port
    /// migration automatically via QUIC Connection IDs).
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.quinn_conn.remote_address()
    }

    /// Local UDP socket address bound by the underlying QUIC endpoint.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Seamlessly rebind this connection's owned client QUIC endpoint onto a
    /// new local UDP socket (for example across NAT/container source-port
    /// changes) without tearing down Stream 0, any of the `L` causal lanes, or
    /// in-flight bulk transfers.
    ///
    /// Connections created via [`crate::tokio::quic::QuicClientEndpoint`] share that
    /// endpoint and should call [`crate::tokio::quic::QuicClientEndpoint::rebind`] instead.
    pub fn rebind_local_socket(&self, socket: std::net::UdpSocket) -> Result<(), QuicDistError> {
        if !self.owns_client_endpoint {
            return Err(QuicDistError::InvalidConfig {
                reason: "connection does not own a standalone UDP endpoint: connections dialed \
                         through a QuicClientEndpoint rebind via QuicClientEndpoint::rebind, and \
                         listener-accepted connections share the accepting listener's socket, \
                         which exposes no rebind",
            });
        }
        socket
            .set_nonblocking(true)
            .map_err(QuicDistError::EndpointRebind)?;
        self.endpoint
            .rebind(socket)
            .map_err(QuicDistError::EndpointRebind)
    }

    /// Leaf certificate presented by the peer during the QUIC TLS 1.3 handshake.
    #[must_use]
    pub fn peer_certificate(&self) -> Option<&CertificateDer<'static>> {
        self.peer_cert.as_ref()
    }

    /// Whether this connection resumed a cached TLS 1.3 session ticket (`1-RTT`).
    ///
    /// Initiator connections report an inferred TLS resumption flag based on
    /// ticket retrievals observed during the handshake rather than reading TLS
    /// internals directly. Acceptor connections always report `false` because
    /// Quinn does not expose server-side TLS resumption metadata.
    #[must_use]
    pub fn is_session_resumed(&self) -> bool {
        self.session_resumed
    }

    /// Whether the server accepted the initiator's `send_name` as `0-RTT`
    /// early data.
    ///
    /// Early data is attempted when `allow_0rtt_handshake` is enabled and
    /// `0-RTT` state is available; this records whether early data was sent
    /// and accepted by the server. Acceptor connections always report `false`
    /// because Quinn does not expose server-side `0-RTT` acceptance metadata.
    #[must_use]
    pub fn used_0rtt_handshake(&self) -> bool {
        self.used_0rtt_handshake
    }

    /// Aggregate `AtomCache` hit/miss statistics summed across all active
    /// outbound causal lanes.
    ///
    /// Outbound lane encoders only ever encode, so their `inbound_*` counters
    /// are always zero here: inbound lane workers decode with their own
    /// per-lane decoders, which this aggregate does not observe.
    #[must_use]
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        if !self.negotiated_flags.contains(DFlag::DistHdrAtomCache) {
            return None;
        }
        let mut total = AtomCacheStats {
            inbound_entries: 0,
            outbound_entries: 0,
            inbound_hits: 0,
            inbound_misses: 0,
            outbound_hits: 0,
            outbound_misses: 0,
        };
        for slot in self.outbound_lanes.iter().flatten() {
            if let Some(s) = slot.encoder.atom_cache_stats() {
                total.inbound_entries = total.inbound_entries.saturating_add(s.inbound_entries);
                total.outbound_entries = total.outbound_entries.saturating_add(s.outbound_entries);
                total.inbound_hits += s.inbound_hits;
                total.inbound_misses += s.inbound_misses;
                total.outbound_hits += s.outbound_hits;
                total.outbound_misses += s.outbound_misses;
            }
        }
        Some(total)
    }

    /// Snapshot cumulative connection and multi-stream QUIC statistics.
    ///
    /// `inner.atom_cache` covers the outbound causal lanes only; see
    /// [`Self::atom_cache_stats`].
    #[must_use]
    pub fn stats(&self) -> QuicDistStats {
        let active_outbound_lanes = self
            .outbound_lanes
            .iter()
            .zip(self.outbound_raw_lanes.iter())
            .filter(|(a, b)| a.is_some() || b.is_some())
            .count();
        QuicDistStats {
            inner: DistConnectionStats {
                bytes_sent: self.metrics.bytes_sent.load(Ordering::Acquire),
                bytes_received: self.metrics.bytes_received.load(Ordering::Acquire),
                messages_sent: self.messages_sent,
                messages_received: self.messages_received,
                ticks_sent: self.ticks_sent,
                ticks_received: self.ticks_received,
                last_event_at: self.last_event_at,
                connected_at: self.connected_at,
                current_pending_write_bytes: self.pending_write_bytes(),
                negotiated_flags: self.negotiated_flags,
                atom_cache: self.atom_cache_stats(),
            },
            active_outbound_lanes,
            active_inbound_lanes: self.metrics.active_inbound_lanes.load(Ordering::Acquire),
            bulk_transfers_sent: self.bulk_transfers_sent,
            bulk_transfers_received: self.metrics.bulk_transfers_received.load(Ordering::Acquire),
            control_epochs_acked: self.control_epochs_acked,
            session_resumed: self.session_resumed,
            used_0rtt_handshake: self.used_0rtt_handshake,
            remote_address: self.quinn_conn.remote_address(),
        }
    }

    /// Drain queued lifecycle diagnostic events.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.lifecycle_queue.drain(..).collect()
    }

    /// Send an explicit epoch synchronization barrier on Stream Class 0 and
    /// await the peer's Stream Class 0 acknowledgment while servicing inbound
    /// frames.
    pub async fn sync_epoch(&mut self) -> Result<u64, QuicDistError> {
        if self.closed_signaled
            || self.post_close_failed
            || self.metrics.fatal_transport_closed.load(Ordering::Acquire)
        {
            return Err(QuicDistError::Closed);
        }
        let epoch = self.next_epoch_id;
        self.next_epoch_id += 1;
        let (tx, mut rx) = oneshot::channel();
        // Publish the sync command before installing the waiter: a failed
        // publication leaves no map entry behind, and between the send and
        // the registration there is no await, so no acknowledgement can be
        // ingested in the gap.
        self.ctrl_tx
            .send(ControlWriteCmd::EpochSync(epoch))
            .map_err(|_| QuicDistError::Closed)?;
        self.pending_epoch_waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(epoch)
            .or_default()
            .push(tx);
        let _guard = SyncEpochGuard {
            waiters: Arc::clone(&self.pending_epoch_waiters),
            epoch,
        };

        let deadline = saturating_tokio_deadline(time::Instant::now(), self.net_ticktime);
        loop {
            if time::Instant::now() >= deadline {
                return Err(QuicDistError::Timeout {
                    stage: TimeoutStage::Read,
                });
            }
            ::tokio::select! {
                biased;
                res = &mut rx => {
                    return match res {
                        Ok(()) => Ok(epoch),
                        Err(_) => Err(QuicDistError::Closed),
                    };
                }
                maybe_sig = self.inbound_rx.recv() => {
                    match maybe_sig {
                        Some(sig) => {
                            self.ingest_signal(sig);
                            if self.closed_signaled {
                                return Err(QuicDistError::Closed);
                            }
                            let acked = self
                                .pending_epoch_waiters
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .get(&epoch)
                                .is_none_or(Vec::is_empty);
                            if acked {
                                // The ack for this epoch arrived inside the
                                // ingested batch.
                                return Ok(epoch);
                            }
                        }
                        None => {
                            self.emit_closed_once(NodeDownReason::ConnectionClosed);
                            return Err(QuicDistError::Closed);
                        }
                    }
                }
                _ = time::sleep_until(deadline) => {
                    return Err(QuicDistError::Timeout { stage: TimeoutStage::Read });
                }
            }
        }
    }

    /// Poll for inbound [`QuicInboundFrame`]s (both standard [`DistEvent`]s and
    /// zero-AST raw pass-through frames) up to `timeout`.
    ///
    /// Cancellation-safe: per-lane and control stream readers run in dedicated
    /// tasks and preserve partial frame state across cancelled futures.
    ///
    /// Stream Class 0 keepalive ticks fire periodically every `tick_interval`
    /// independently of data-lane writes, while inbound byte progress across
    /// any QUIC stream (including in-progress bulk transfers) refreshes the
    /// dead-peer `not_responding_at` window.
    pub async fn poll_frames_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<QuicInboundFrame>, QuicDistError> {
        let caller_deadline = saturating_deadline(Instant::now(), timeout);
        if !self.post_close_failed && !self.closed_signaled {
            let mut hit_deadline = false;
            while let Ok(sig) = self.inbound_rx.try_recv() {
                self.ingest_signal(sig);
                if self.closed_signaled {
                    // Terminal publication is final in its batch: stop here
                    // so the close stays the last queued event.
                    break;
                }
                if Instant::now() >= caller_deadline {
                    hit_deadline = true;
                    break;
                }
            }
            self.maybe_update_backpressure_events();
            if !self.closed_signaled
                && !hit_deadline
                && self.metrics.fatal_transport_closed.load(Ordering::Acquire)
            {
                let reason = self.metrics.take_close_reason();
                self.emit_closed_once(reason);
            }
        }
        if !self.event_queue.is_empty() {
            if self.closed_signaled {
                self.post_close_failed = true;
            }
            return Ok(self.event_queue.drain(..).collect());
        }
        if self.post_close_failed || self.closed_signaled {
            self.post_close_failed = true;
            if let Some(err) = self.metrics.take_fatal_write() {
                return Err(err);
            }
            return Err(QuicDistError::Closed);
        }

        loop {
            let now = Instant::now();
            let last_rx = self.metrics.last_rx_at();
            if last_rx > self.last_read_at {
                self.last_read_at = last_rx;
                self.not_responding_at = saturating_deadline(last_rx, self.net_ticktime);
            }
            if now >= self.not_responding_at {
                self.push_lifecycle(DistConnectionEvent::PeerNotResponding);
                self.emit_closed_once(NodeDownReason::NetTickTimeout);
                self.quinn_conn.close(
                    quinn::VarInt::from_u32(APP_ERR_NORMAL_CLOSE),
                    b"net_tick_timeout",
                );
                return Ok(self.event_queue.drain(..).collect());
            }
            if now.saturating_duration_since(self.last_tick_enqueued_at) >= self.tick_interval {
                if self.ctrl_tx.send(ControlWriteCmd::Tick).is_err() {
                    let reason = NodeDownReason::SendNetTickFailed {
                        source: Arc::new(QuicDistError::Closed),
                    };
                    self.emit_closed_once(reason);
                    return Ok(self.event_queue.drain(..).collect());
                }
                self.last_tick_enqueued_at = now;
                self.ticks_sent += 1;
                self.push_lifecycle(DistConnectionEvent::TickSent);
            }
            if now >= caller_deadline {
                return Ok(self.event_queue.drain(..).collect());
            }

            let next_tick_at = saturating_deadline(self.last_tick_enqueued_at, self.tick_interval);
            let wake_at = caller_deadline
                .min(self.not_responding_at)
                .min(next_tick_at);
            let sleep_dur = wake_at.saturating_duration_since(now);

            ::tokio::select! {
                maybe_sig = self.inbound_rx.recv() => {
                    match maybe_sig {
                        Some(sig) => {
                            self.ingest_signal(sig);
                            if self.closed_signaled {
                                // Terminal publication is final in its batch:
                                // deliver the queued events (Closed last).
                                self.post_close_failed = true;
                                return Ok(self.event_queue.drain(..).collect());
                            }
                            while let Ok(more) = self.inbound_rx.try_recv() {
                                self.ingest_signal(more);
                                if self.closed_signaled {
                                    break;
                                }
                                if Instant::now() >= caller_deadline {
                                    break;
                                }
                            }
                            if !self.event_queue.is_empty() {
                                if self.closed_signaled {
                                    self.post_close_failed = true;
                                }
                                return Ok(self.event_queue.drain(..).collect());
                            }
                        }
                        None => {
                            let reason = self.metrics.take_close_reason();
                            self.emit_closed_once(reason);
                            return Ok(self.event_queue.drain(..).collect());
                        }
                    }
                }
                _ = time::sleep(sleep_dur) => {}
            }
        }
    }

    /// Poll for inbound [`DistEvent`]s up to `timeout` (returning `Ok(vec![])`
    /// if `timeout` elapses with the connection still healthy).
    ///
    /// Cancellation-safe: per-lane and control stream readers run in dedicated
    /// tasks and preserve partial frame state across cancelled futures.
    pub async fn poll_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<DistEvent>, QuicDistError> {
        let frames = self.poll_frames_with_timeout(timeout).await?;
        let mut events = Vec::with_capacity(frames.len());
        for frame in frames {
            match frame {
                QuicInboundFrame::Dist(ev) => events.push(ev),
                QuicInboundFrame::Raw {
                    class: QuicFrameClass::Dist,
                    body,
                    ..
                } => {
                    let decoder = self.raw_compat_decoder.get_or_insert_with(|| {
                        let compat_flags = self
                            .negotiated_flags
                            .clear(DFlag::DistHdrAtomCache)
                            .clear(DFlag::Fragments);
                        Connection::establish(
                            compat_flags,
                            self.local_creation,
                            self.peer_info.creation,
                        )
                    });
                    let mut framed = Vec::with_capacity(4 + body.len());
                    framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
                    framed.extend_from_slice(&body);
                    let mut saw_bad_frame = false;
                    for ev in decoder.feed_bytes(&framed) {
                        let is_bad = matches!(ev, DistEvent::BadFrame { .. });
                        events.push(ev);
                        if is_bad {
                            saw_bad_frame = true;
                            break;
                        }
                    }
                    if saw_bad_frame {
                        self.emit_closed_once(NodeDownReason::ConnectionClosed);
                        self.post_close_failed = true;
                        self.quinn_conn
                            .close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), b"bad_frame");
                        for queued in self.event_queue.drain(..) {
                            if let QuicInboundFrame::Dist(ev) = queued {
                                events.push(ev);
                            }
                        }
                        break;
                    }
                }
                QuicInboundFrame::Raw {
                    class: QuicFrameClass::Hub,
                    ..
                } => {}
            }
        }
        Ok(events)
    }

    /// Best-effort close of Stream Class 0, active causal lanes, and the
    /// underlying QUIC connection.
    ///
    /// Disposal is bounded and best-effort: lane finish requests and the
    /// Stream 0 GOAWAY are queued and awaited within a shared `250 ms` window
    /// before worker tasks are aborted and the QUIC connection is closed with
    /// `APP_ERR_NORMAL_CLOSE`. Quinn finishes a stream locally; it does not
    /// acknowledge delivery, and a connection close may discard stream data
    /// the peer has not yet read. Bytes accepted for transmission before
    /// `close` are released to the transport on a best-effort basis, and this
    /// method always returns `Ok(())`; a caller that needs delivery
    /// confirmation must use [`AsyncAdapter::send`] (which awaits the write
    /// result) before closing.
    pub async fn close(mut self) -> Result<(), QuicDistError> {
        await_close_barriers(
            &mut self.outbound_lanes,
            &mut self.outbound_raw_lanes,
            &self.ctrl_tx,
            Duration::from_millis(250),
        )
        .await;
        self.rendezvous.close_all();
        self.task_registry.abort_all();
        self.quinn_conn
            .close(quinn::VarInt::from_u32(APP_ERR_NORMAL_CLOSE), b"closed");
        self.closed_signaled = true;
        self.post_close_failed = true;
        Ok(())
    }

    fn push_lifecycle(&mut self, event: DistConnectionEvent) {
        if self.lifecycle_queue.len() >= LIFECYCLE_QUEUE_CAPACITY {
            self.lifecycle_queue.pop_front();
        }
        self.lifecycle_queue.push_back(event);
    }

    fn emit_closed_once(&mut self, reason: NodeDownReason) {
        if !self.closed_signaled {
            self.closed_signaled = true;
            self.push_lifecycle(DistConnectionEvent::PeerClosed {
                reason: reason.clone(),
            });
            self.push_lifecycle(DistConnectionEvent::Closed);
            self.event_queue
                .push_back(QuicInboundFrame::Dist(DistEvent::Closed { reason }));
        }
        // Close and drain the bounded ingress channel so no post-close signals
        // remain retained and any worker parked on `send().await` wakes immediately.
        self.inbound_rx.close();
        while self.inbound_rx.try_recv().is_ok() {}
        // Waiters can never be satisfied on a closed connection; release
        // their entries instead of holding them until disposal.
        self.pending_epoch_waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn ingest_signal(&mut self, sig: InboundSignal) {
        if self.closed_signaled {
            return;
        }
        let now = Instant::now();
        match sig {
            InboundSignal::Event { evt } => {
                self.last_read_at = now;
                self.not_responding_at = saturating_deadline(now, self.net_ticktime);
                self.last_event_at = Some(now);
                match &evt {
                    DistEvent::Tick => {
                        self.ticks_received += 1;
                        self.push_lifecycle(DistConnectionEvent::TickReceived);
                        self.event_queue.push_back(QuicInboundFrame::Dist(evt));
                    }
                    DistEvent::Message(_) => {
                        self.messages_received += 1;
                        self.event_queue.push_back(QuicInboundFrame::Dist(evt));
                    }
                    DistEvent::BadFrame { .. } => {
                        self.event_queue.push_back(QuicInboundFrame::Dist(evt));
                        self.emit_closed_once(NodeDownReason::ConnectionClosed);
                    }
                    DistEvent::Closed { reason } => {
                        self.emit_closed_once(reason.clone());
                    }
                    DistEvent::FragmentFrame { .. } => {
                        self.event_queue.push_back(QuicInboundFrame::Dist(evt));
                    }
                }
            }
            InboundSignal::RawFrame { lane, class, body } => {
                self.last_read_at = now;
                self.not_responding_at = saturating_deadline(now, self.net_ticktime);
                self.last_event_at = Some(now);
                self.messages_received += 1;
                self.event_queue
                    .push_back(QuicInboundFrame::Raw { lane, class, body });
            }
            InboundSignal::ControlEpochAck(epoch) => {
                self.last_read_at = now;
                self.not_responding_at = saturating_deadline(now, self.net_ticktime);
                self.control_epochs_acked += 1;
                if let Some(waiters) = self
                    .pending_epoch_waiters
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&epoch)
                {
                    for w in waiters {
                        let _ = w.send(());
                    }
                }
            }
            InboundSignal::PeerGoaway => {
                self.metrics
                    .record_transport_closed(NodeDownReason::ConnectionClosed, None);
                let canonical = self.metrics.take_close_reason();
                self.emit_closed_once(canonical);
            }
            InboundSignal::TransportClosed { reason, fatal_err } => {
                self.metrics.record_transport_closed(reason, fatal_err);
                let canonical = self.metrics.take_close_reason();
                self.emit_closed_once(canonical);
            }
        }
    }

    fn maybe_update_backpressure_events(&mut self) {
        let pending = self.pending_write_bytes();
        if let Some(evt) = update_backpressure_state(
            &mut self.backpressure_warned,
            pending,
            self.max_pending_writes_bytes,
            self.backpressure_warn_pct,
            self.backpressure_recover_pct,
        ) {
            self.push_lifecycle(evt);
        }
    }

    /// Per-lane pending-write byte cap derived from `max_pending_writes_bytes`
    /// and `causal_lanes` so one congested lane cannot exhaust the global write
    /// budget and block the remaining lanes.
    #[inline]
    pub fn per_lane_max_pending_writes_bytes(&self) -> usize {
        let divisor = self.causal_lanes.clamp(1, 4);
        (self.max_pending_writes_bytes / divisor).max(1)
    }

    /// Pending outbound bytes currently queued on causal `lane`.
    #[must_use]
    pub fn lane_pending_write_bytes(&self, lane: usize) -> usize {
        self.metrics.lane_pending(lane)
    }

    fn ensure_outbound_lane(&mut self, lane: usize) -> &mut OutboundLaneSlot {
        if self.outbound_lanes[lane].is_none() {
            let encoder = Connection::establish(
                self.negotiated_flags,
                self.local_creation,
                self.peer_info.creation,
            );
            let (tx, rx) = mpsc::unbounded_channel();
            let handle = spawn_lane_writer_task(
                self.quinn_conn.clone(),
                STREAM_CLASS_CAUSAL,
                lane as u8,
                rx,
                Arc::clone(&self.metrics),
                self.inbound_tx.clone(),
            );
            self.task_registry.register(handle.abort_handle());
            self.outbound_lanes[lane] = Some(OutboundLaneSlot { encoder, tx });
        }
        self.outbound_lanes[lane]
            .as_mut()
            .expect("lane initialized")
    }

    fn ensure_outbound_raw_lane(&mut self, lane: usize) -> &mut RawOutboundLaneSlot {
        if self.outbound_raw_lanes[lane].is_none() {
            let (tx, rx) = mpsc::unbounded_channel();
            let handle = spawn_lane_writer_task(
                self.quinn_conn.clone(),
                STREAM_CLASS_RAW_CAUSAL,
                lane as u8,
                rx,
                Arc::clone(&self.metrics),
                self.inbound_tx.clone(),
            );
            self.task_registry.register(handle.abort_handle());
            self.outbound_raw_lanes[lane] = Some(RawOutboundLaneSlot { tx });
        }
        self.outbound_raw_lanes[lane]
            .as_mut()
            .expect("raw lane initialized")
    }

    /// Enqueue a zero-AST raw frame body on the causal lane selected by
    /// `sender` with authenticated [`QuicFrameClass`], offloading bodies
    /// `>= bulk_threshold_bytes` onto a dedicated raw ephemeral bulk stream.
    ///
    /// Enforces both per-lane and connection-wide write watermarks so one
    /// congested lane cannot block unrelated lanes.
    pub fn enqueue_raw_frame(
        &mut self,
        sender: SenderKey<'_>,
        class: QuicFrameClass,
        body: Vec<u8>,
    ) -> Result<(), RawEnqueueError> {
        if self.closed_signaled
            || self.post_close_failed
            || self.metrics.fatal_transport_closed.load(Ordering::Acquire)
        {
            let err = self
                .metrics
                .take_fatal_write()
                .unwrap_or(QuicDistError::Closed);
            return Err(RawEnqueueError::Fatal(err));
        }

        let lane = causal_lane_for_sender(sender, self.causal_lanes);
        let global_pending = self.pending_write_bytes();
        let lane_pending = self.metrics.lane_pending(lane);
        if global_pending >= self.max_pending_writes_bytes {
            return Err(RawEnqueueError::BufferFull {
                body,
                pending_bytes: global_pending,
            });
        }
        if lane_pending >= self.per_lane_max_pending_writes_bytes() {
            return Err(RawEnqueueError::BufferFull {
                body,
                pending_bytes: lane_pending,
            });
        }

        if body.is_empty() || body.len() > MAX_FRAME_LEN {
            return Err(RawEnqueueError::Fatal(QuicDistError::ProtocolViolation {
                reason: format!("raw QUIC frame length {} out of bounds", body.len()),
            }));
        }

        if body.len() >= self.bulk_threshold_bytes {
            let seq = self.next_bulk_seq;
            self.next_bulk_seq += 1;
            let token = BulkTransferToken::new(self.conn_nonce, seq);
            let ticket_frame = encode_bulk_ticket_frame(token).to_vec();

            let total_added = body.len() + BULK_TICKET_FRAME_LEN;
            self.metrics.add_lane_pending(lane, total_added);

            let (bulk_done_tx, _bulk_done_rx) = oneshot::channel();
            let slot = self.ensure_outbound_raw_lane(lane);
            if slot
                .tx
                .send(LaneWriteCmd::Frame {
                    bytes: ticket_frame,
                    done: None,
                })
                .is_err()
            {
                self.metrics.sub_lane_pending(lane, total_added);
                return Err(RawEnqueueError::Fatal(QuicDistError::Closed));
            }

            let bulk_handle = spawn_ephemeral_raw_bulk_writer_task(
                self.quinn_conn.clone(),
                lane as u8,
                token,
                class,
                body,
                Arc::clone(&self.metrics),
                self.inbound_tx.clone(),
                bulk_done_tx,
            );
            self.task_registry.register(bulk_handle.abort_handle());

            self.messages_sent += 1;
            self.bulk_transfers_sent += 1;
            self.maybe_update_backpressure_events();
            return Ok(());
        }

        let wire_body_len = u32::try_from(1 + body.len()).map_err(|_| {
            RawEnqueueError::Fatal(QuicDistError::ProtocolViolation {
                reason: "raw QUIC frame length overflow".to_owned(),
            })
        })?;
        let mut framed = Vec::with_capacity(5 + body.len());
        framed.extend_from_slice(&wire_body_len.to_be_bytes());
        framed.push(class.to_wire());
        framed.extend_from_slice(&body);

        let byte_len = framed.len();
        self.metrics.add_lane_pending(lane, byte_len);

        let lane_tx = self.ensure_outbound_raw_lane(lane).tx.clone();
        if lane_tx
            .send(LaneWriteCmd::Frame {
                bytes: framed,
                done: None,
            })
            .is_err()
        {
            self.metrics.sub_lane_pending(lane, byte_len);
            return Err(RawEnqueueError::Fatal(QuicDistError::Closed));
        }

        self.messages_sent += 1;
        self.maybe_update_backpressure_events();
        Ok(())
    }

    fn dispatch_outbound(
        &mut self,
        msg: DistMessage,
        await_write: bool,
    ) -> Result<Option<oneshot::Receiver<Result<(), QuicDistError>>>, QuicDistError> {
        if self.closed_signaled
            || self.post_close_failed
            || self.metrics.fatal_transport_closed.load(Ordering::Acquire)
        {
            if let Some(err) = self.metrics.take_fatal_write() {
                return Err(err);
            }
            return Err(QuicDistError::Closed);
        }

        let lane = causal_lane_for(&msg, self.causal_lanes);
        let is_bulk =
            estimated_payload_bytes(&msg, self.bulk_threshold_bytes) >= self.bulk_threshold_bytes;

        if is_bulk {
            let bulk_bytes = self.bulk_encoder.send(msg)?;
            let seq = self.next_bulk_seq;
            self.next_bulk_seq += 1;
            let token = BulkTransferToken::new(self.conn_nonce, seq);
            let ticket_frame = encode_bulk_ticket_frame(token).to_vec();

            let total_added = bulk_bytes.len() + BULK_TICKET_FRAME_LEN;
            self.metrics.add_lane_pending(lane, total_added);

            let (done_tx, done_rx) = if await_write {
                let (tx, rx) = oneshot::channel();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

            let (bulk_done_tx, bulk_done_rx) = oneshot::channel();
            let (ticket_done_tx, ticket_done_rx) = oneshot::channel();

            // Enqueue the causal ticket first so a closed lane rolls back the
            // full byte reservation before spawning an ephemeral bulk writer.
            let slot = self.ensure_outbound_lane(lane);
            if slot
                .tx
                .send(LaneWriteCmd::Frame {
                    bytes: ticket_frame,
                    done: Some(ticket_done_tx),
                })
                .is_err()
            {
                self.metrics.sub_lane_pending(lane, total_added);
                return Err(QuicDistError::Closed);
            }

            let bulk_handle = spawn_ephemeral_bulk_writer_task(
                self.quinn_conn.clone(),
                lane as u8,
                token,
                bulk_bytes,
                Arc::clone(&self.metrics),
                self.inbound_tx.clone(),
                bulk_done_tx,
            );
            self.task_registry.register(bulk_handle.abort_handle());

            if let Some(caller_done) = done_tx {
                ::tokio::spawn(async move {
                    let r1 = bulk_done_rx.await.unwrap_or(Err(QuicDistError::Closed));
                    let r2 = ticket_done_rx.await.unwrap_or(Err(QuicDistError::Closed));
                    let _ = caller_done.send(r1.and(r2));
                });
            }

            self.messages_sent += 1;
            self.bulk_transfers_sent += 1;
            self.maybe_update_backpressure_events();
            Ok(done_rx)
        } else {
            let (bytes, lane_tx) = {
                let slot = self.ensure_outbound_lane(lane);
                (slot.encoder.send(msg)?, slot.tx.clone())
            };
            let byte_len = bytes.len();
            self.metrics.add_lane_pending(lane, byte_len);

            let (done_tx, done_rx) = if await_write {
                let (tx, rx) = oneshot::channel();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

            if lane_tx
                .send(LaneWriteCmd::Frame {
                    bytes,
                    done: done_tx,
                })
                .is_err()
            {
                self.metrics.sub_lane_pending(lane, byte_len);
                return Err(QuicDistError::Closed);
            }

            self.messages_sent += 1;
            self.maybe_update_backpressure_events();
            Ok(done_rx)
        }
    }
}

impl AsyncAdapter for QuicDistConnection {
    type Error = QuicDistError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        let rx = self
            .dispatch_outbound(msg, true)?
            .expect("await_write=true always returns receiver");
        rx.await.unwrap_or(Err(QuicDistError::Closed))
    }

    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        if self.closed_signaled
            || self.post_close_failed
            || self.metrics.fatal_transport_closed.load(Ordering::Acquire)
        {
            let err = self
                .metrics
                .take_fatal_write()
                .unwrap_or(QuicDistError::Closed);
            return Err(EnqueueError::Fatal(err));
        }

        // Check global AND per-lane watermarks BEFORE mutating any lane
        // AtomCache so a refused message can be handed back intact without
        // desynchronizing the cache, and one congested lane cannot block the
        // remaining lanes.
        let lane = causal_lane_for(&msg, self.causal_lanes);
        let pending = self.pending_write_bytes();
        if pending >= self.max_pending_writes_bytes {
            return Err(EnqueueError::BufferFull {
                msg: Box::new(msg),
                pending_bytes: pending,
            });
        }
        let lane_pending = self.metrics.lane_pending(lane);
        if lane_pending >= self.per_lane_max_pending_writes_bytes() {
            return Err(EnqueueError::BufferFull {
                msg: Box::new(msg),
                pending_bytes: lane_pending,
            });
        }

        self.dispatch_outbound(msg, false)
            .map(|_| ())
            .map_err(EnqueueError::Fatal)
    }

    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        if self.closed_signaled
            || self.post_close_failed
            || self.metrics.fatal_transport_closed.load(Ordering::Acquire)
        {
            // Apply the same live-state predicate as outbound dispatch without
            // setting `post_close_failed` or calling `emit_closed_once`, so a
            // subsequent `poll_with_timeout` still drains pre-close signals
            // from `inbound_rx` and delivers `DistEvent::Closed` last.
            if let Some(err) = self.metrics.take_fatal_write() {
                return Err(err);
            }
            return Err(QuicDistError::Closed);
        }
        let flushed = self
            .metrics
            .flushed_since_last_check
            .swap(0, Ordering::AcqRel);
        self.maybe_update_backpressure_events();
        Ok(flushed)
    }

    fn pending_write_bytes(&self) -> usize {
        self.metrics.pending_write_bytes.load(Ordering::Acquire)
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        let window = self.net_ticktime;
        self.poll_with_timeout(window).await
    }

    fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }
}

// ---------------------------------------------------------------------------
// Background Stream Class 0 / 1 / 2 Tokio Tasks
// ---------------------------------------------------------------------------

fn spawn_control_writer_task(
    mut send: quinn::SendStream,
    mut rx: mpsc::UnboundedReceiver<ControlWriteCmd>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) -> JoinHandle<()> {
    ::tokio::spawn(async move {
        while let Some(cmd) = rx.recv().await {
            let res = match cmd {
                ControlWriteCmd::Tick => {
                    let r = send.write_all(&[0u8; 4]).await;
                    if r.is_ok() {
                        metrics.bytes_sent.fetch_add(4, Ordering::AcqRel);
                        Ok(())
                    } else {
                        let e = r.expect_err("checked Err above");
                        notify_transport_closed(
                            &metrics,
                            &inbound_tx,
                            NodeDownReason::SendNetTickFailed {
                                source: Arc::new(QuicDistError::Closed),
                            },
                            Some(QuicDistError::Write(e)),
                        );
                        Err(())
                    }
                }
                ControlWriteCmd::EpochSync(epoch) => {
                    let frame = encode_ctrl_epoch_frame(TAG_CTRL_EPOCH_SYNC, epoch);
                    let r = send.write_all(&frame).await;
                    if r.is_ok() {
                        metrics
                            .bytes_sent
                            .fetch_add(frame.len() as u64, Ordering::AcqRel);
                    }
                    r.map_err(|e| {
                        notify_transport_closed(
                            &metrics,
                            &inbound_tx,
                            NodeDownReason::ConnectionClosed,
                            Some(QuicDistError::Write(e)),
                        );
                    })
                }
                ControlWriteCmd::EpochAck(epoch) => {
                    let frame = encode_ctrl_epoch_frame(TAG_CTRL_EPOCH_ACK, epoch);
                    let r = send.write_all(&frame).await;
                    if r.is_ok() {
                        metrics
                            .bytes_sent
                            .fetch_add(frame.len() as u64, Ordering::AcqRel);
                    }
                    r.map_err(|e| {
                        notify_transport_closed(
                            &metrics,
                            &inbound_tx,
                            NodeDownReason::ConnectionClosed,
                            Some(QuicDistError::Write(e)),
                        );
                    })
                }
                ControlWriteCmd::Goaway(done) => {
                    let frame = encode_ctrl_goaway_frame();
                    let _ = send.write_all(&frame).await;
                    let _ = send.finish();
                    let _ = done.send(());
                    return;
                }
            };
            if res.is_err() {
                return;
            }
        }
    })
}

fn spawn_control_reader_task(
    quinn_conn: quinn::Connection,
    mut recv: quinn::RecvStream,
    initial_unread: Vec<u8>,
    ctrl_tx: mpsc::UnboundedSender<ControlWriteCmd>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) -> JoinHandle<()> {
    ::tokio::spawn(async move {
        let mut buf = initial_unread;
        let mut scratch = [0u8; 4096];
        loop {
            let mut consumed = 0usize;
            while buf.len().saturating_sub(consumed) >= 4 {
                let unread = &buf[consumed..];
                let len = u32::from_be_bytes([unread[0], unread[1], unread[2], unread[3]]) as usize;
                if len == 0 {
                    consumed += 4;
                    let _ = inbound_tx
                        .send(InboundSignal::Event {
                            evt: DistEvent::Tick,
                        })
                        .await;
                    continue;
                }
                if len > 1024 {
                    notify_transport_closed(
                        &metrics,
                        &inbound_tx,
                        NodeDownReason::ConnectionClosed,
                        Some(QuicDistError::ProtocolViolation {
                            reason: format!("oversized Stream 0 frame ({len} B)"),
                        }),
                    );
                    quinn_conn.close(
                        quinn::VarInt::from_u32(APP_ERR_PROTOCOL),
                        b"oversized control stream frame",
                    );
                    return;
                }
                if unread.len() < 4 + len {
                    break;
                }
                let body = &unread[4..4 + len];
                consumed += 4 + len;
                if body.len() == 10 && body[0] == ETF_VERSION && body[1] == TAG_CTRL_EPOCH_SYNC {
                    let epoch = u64::from_be_bytes(body[2..10].try_into().unwrap());
                    let _ = ctrl_tx.send(ControlWriteCmd::EpochAck(epoch));
                } else if body.len() == 10
                    && body[0] == ETF_VERSION
                    && body[1] == TAG_CTRL_EPOCH_ACK
                {
                    let epoch = u64::from_be_bytes(body[2..10].try_into().unwrap());
                    let _ = inbound_tx.send(InboundSignal::ControlEpochAck(epoch)).await;
                } else if body.len() == 2 && body[0] == ETF_VERSION && body[1] == TAG_CTRL_GOAWAY {
                    metrics.record_transport_closed(NodeDownReason::ConnectionClosed, None);
                    let _ = inbound_tx.try_send(InboundSignal::PeerGoaway);
                    return;
                } else {
                    notify_transport_closed(
                        &metrics,
                        &inbound_tx,
                        NodeDownReason::ConnectionClosed,
                        Some(QuicDistError::ProtocolViolation {
                            reason: "unrecognized frame on Stream Class 0".to_owned(),
                        }),
                    );
                    quinn_conn.close(
                        quinn::VarInt::from_u32(APP_ERR_PROTOCOL),
                        b"unknown control stream frame",
                    );
                    return;
                }
            }
            if consumed > 0 {
                buf.drain(..consumed);
            }
            match recv.read(&mut scratch).await {
                Ok(Some(n)) => {
                    metrics.record_rx_bytes(n as u64);
                    buf.extend_from_slice(&scratch[..n]);
                }
                Ok(None) => {
                    notify_transport_closed(
                        &metrics,
                        &inbound_tx,
                        NodeDownReason::ConnectionClosed,
                        None,
                    );
                    return;
                }
                Err(e) => {
                    notify_transport_closed(
                        &metrics,
                        &inbound_tx,
                        NodeDownReason::ConnectionClosed,
                        Some(QuicDistError::Read(e)),
                    );
                    return;
                }
            }
        }
    })
}

fn spawn_lane_writer_task(
    quinn_conn: quinn::Connection,
    stream_class: u8,
    lane_idx: u8,
    mut rx: mpsc::UnboundedReceiver<LaneWriteCmd>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) -> JoinHandle<()> {
    let lane = usize::from(lane_idx);
    ::tokio::spawn(async move {
        let mut stream: Option<quinn::SendStream> = None;
        while let Some(cmd) = rx.recv().await {
            match cmd {
                LaneWriteCmd::Frame { bytes, done } => {
                    let len = bytes.len();
                    if stream.is_none() {
                        match quinn_conn.open_uni().await {
                            Ok(mut s) => {
                                if let Err(e) = s.write_all(&[stream_class, lane_idx]).await {
                                    metrics.sub_lane_pending(lane, len);
                                    let qerr = QuicDistError::Write(e);
                                    if let Some(d) = done {
                                        let _ = d.send(Err(QuicDistError::Closed));
                                    }
                                    notify_transport_closed(
                                        &metrics,
                                        &inbound_tx,
                                        NodeDownReason::ConnectionClosed,
                                        Some(qerr),
                                    );
                                    return;
                                }
                                metrics.bytes_sent.fetch_add(2, Ordering::AcqRel);
                                stream = Some(s);
                            }
                            Err(e) => {
                                metrics.sub_lane_pending(lane, len);
                                let qerr = QuicDistError::Connection(e);
                                if let Some(d) = done {
                                    let _ = d.send(Err(QuicDistError::Closed));
                                }
                                notify_transport_closed(
                                    &metrics,
                                    &inbound_tx,
                                    NodeDownReason::ConnectionClosed,
                                    Some(qerr),
                                );
                                return;
                            }
                        }
                    }

                    let s = stream.as_mut().expect("stream opened");
                    match s.write_all(&bytes).await {
                        Ok(()) => {
                            metrics.sub_lane_pending(lane, len);
                            metrics
                                .flushed_since_last_check
                                .fetch_add(len, Ordering::AcqRel);
                            metrics.bytes_sent.fetch_add(len as u64, Ordering::AcqRel);
                            if let Some(d) = done {
                                let _ = d.send(Ok(()));
                            }
                        }
                        Err(e) => {
                            metrics.sub_lane_pending(lane, len);
                            let qerr = QuicDistError::Write(e);
                            if let Some(d) = done {
                                let _ = d.send(Err(QuicDistError::Closed));
                            }
                            notify_transport_closed(
                                &metrics,
                                &inbound_tx,
                                NodeDownReason::ConnectionClosed,
                                Some(qerr),
                            );
                            return;
                        }
                    }
                }
                LaneWriteCmd::Finish(done) => {
                    if let Some(mut s) = stream.take() {
                        let _ = s.finish();
                    }
                    let _ = done.send(());
                    return;
                }
            }
        }
    })
}

fn spawn_ephemeral_bulk_writer_task(
    quinn_conn: quinn::Connection,
    lane_idx: u8,
    token: BulkTransferToken,
    bulk_bytes: Vec<u8>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
    done: oneshot::Sender<Result<(), QuicDistError>>,
) -> JoinHandle<()> {
    let lane = usize::from(lane_idx);
    ::tokio::spawn(async move {
        let len = bulk_bytes.len();
        let mut s = match quinn_conn.open_uni().await {
            Ok(s) => s,
            Err(e) => {
                metrics.sub_lane_pending(lane, len);
                let _ = done.send(Err(QuicDistError::Connection(e.clone())));
                notify_transport_closed(
                    &metrics,
                    &inbound_tx,
                    NodeDownReason::ConnectionClosed,
                    Some(QuicDistError::Connection(e)),
                );
                return;
            }
        };

        let mut header = [0u8; 18];
        header[0] = STREAM_CLASS_BULK;
        header[1] = lane_idx;
        header[2..18].copy_from_slice(&token.0);

        if let Err(e) = s.write_all(&header).await {
            metrics.sub_lane_pending(lane, len);
            let _ = done.send(Err(QuicDistError::Closed));
            notify_transport_closed(
                &metrics,
                &inbound_tx,
                NodeDownReason::ConnectionClosed,
                Some(QuicDistError::Write(e)),
            );
            return;
        }
        metrics
            .bytes_sent
            .fetch_add(header.len() as u64, Ordering::AcqRel);

        match s.write_all(&bulk_bytes).await {
            Ok(()) => {
                let _ = s.finish();
                metrics.sub_lane_pending(lane, len);
                metrics
                    .flushed_since_last_check
                    .fetch_add(len, Ordering::AcqRel);
                metrics.bytes_sent.fetch_add(len as u64, Ordering::AcqRel);
                let _ = done.send(Ok(()));
            }
            Err(e) => {
                metrics.sub_lane_pending(lane, len);
                let _ = done.send(Err(QuicDistError::Closed));
                notify_transport_closed(
                    &metrics,
                    &inbound_tx,
                    NodeDownReason::ConnectionClosed,
                    Some(QuicDistError::Write(e)),
                );
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_ephemeral_raw_bulk_writer_task(
    quinn_conn: quinn::Connection,
    lane_idx: u8,
    token: BulkTransferToken,
    class: QuicFrameClass,
    body: Vec<u8>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
    done: oneshot::Sender<Result<(), QuicDistError>>,
) -> JoinHandle<()> {
    let lane = usize::from(lane_idx);
    ::tokio::spawn(async move {
        let len = body.len();
        let mut s = match quinn_conn.open_uni().await {
            Ok(s) => s,
            Err(e) => {
                metrics.sub_lane_pending(lane, len);
                let _ = done.send(Err(QuicDistError::Connection(e.clone())));
                notify_transport_closed(
                    &metrics,
                    &inbound_tx,
                    NodeDownReason::ConnectionClosed,
                    Some(QuicDistError::Connection(e)),
                );
                return;
            }
        };

        let mut header = [0u8; 23];
        header[0] = STREAM_CLASS_RAW_BULK;
        header[1] = lane_idx;
        header[2..18].copy_from_slice(&token.0);
        header[18] = class.to_wire();
        header[19..23].copy_from_slice(&(len as u32).to_be_bytes());

        if let Err(e) = s.write_all(&header).await {
            metrics.sub_lane_pending(lane, len);
            let _ = done.send(Err(QuicDistError::Closed));
            notify_transport_closed(
                &metrics,
                &inbound_tx,
                NodeDownReason::ConnectionClosed,
                Some(QuicDistError::Write(e)),
            );
            return;
        }
        metrics
            .bytes_sent
            .fetch_add(header.len() as u64, Ordering::AcqRel);

        match s.write_all(&body).await {
            Ok(()) => {
                let _ = s.finish();
                metrics.sub_lane_pending(lane, len);
                metrics
                    .flushed_since_last_check
                    .fetch_add(len, Ordering::AcqRel);
                metrics.bytes_sent.fetch_add(len as u64, Ordering::AcqRel);
                let _ = done.send(Ok(()));
            }
            Err(e) => {
                metrics.sub_lane_pending(lane, len);
                let _ = done.send(Err(QuicDistError::Closed));
                notify_transport_closed(
                    &metrics,
                    &inbound_tx,
                    NodeDownReason::ConnectionClosed,
                    Some(QuicDistError::Write(e)),
                );
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_uni_acceptor_task(
    quinn_conn: quinn::Connection,
    negotiated_flags: DFlags,
    bulk_flags: DFlags,
    local_creation: u32,
    peer_creation: u32,
    max_lanes: usize,
    rendezvous: Arc<BulkRendezvous>,
    task_registry: Arc<TaskRegistry>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) -> JoinHandle<()> {
    ::tokio::spawn(async move {
        let seen_lanes: Arc<Vec<AtomicBool>> =
            Arc::new((0..max_lanes).map(|_| AtomicBool::new(false)).collect());
        let seen_raw_lanes: Arc<Vec<AtomicBool>> =
            Arc::new((0..max_lanes).map(|_| AtomicBool::new(false)).collect());
        loop {
            let mut uni = match quinn_conn.accept_uni().await {
                Ok(s) => s,
                Err(_) => {
                    rendezvous.close_all();
                    return;
                }
            };

            let qc = quinn_conn.clone();
            let rv = Arc::clone(&rendezvous);
            let m = Arc::clone(&metrics);
            let tx = inbound_tx.clone();
            let seen = Arc::clone(&seen_lanes);
            let seen_raw = Arc::clone(&seen_raw_lanes);
            let child = ::tokio::spawn(async move {
                let mut hdr = [0u8; 2];
                if let Err(e) = uni.read_exact(&mut hdr).await {
                    if qc.close_reason().is_some() {
                        rv.close_all();
                        return;
                    }
                    fail_bulk_or_uni_stream(
                        &qc,
                        &rv,
                        &m,
                        &tx,
                        b"truncated unidirectional stream header",
                        QuicDistError::ReadExact(e),
                    );
                    return;
                }
                m.record_rx_bytes(2);
                let class = hdr[0];
                let lane_idx = hdr[1] as usize;

                match class {
                    STREAM_CLASS_CAUSAL => {
                        if lane_idx >= max_lanes || seen[lane_idx].swap(true, Ordering::AcqRel) {
                            fail_bulk_or_uni_stream(
                                &qc,
                                &rv,
                                &m,
                                &tx,
                                b"invalid or duplicate causal lane stream",
                                QuicDistError::ProtocolViolation {
                                    reason: format!(
                                        "invalid or duplicate Stream Class 1 lane index {lane_idx}"
                                    ),
                                },
                            );
                            return;
                        }
                        m.active_inbound_lanes.fetch_add(1, Ordering::AcqRel);

                        let decoder =
                            Connection::establish(negotiated_flags, local_creation, peer_creation);
                        run_inbound_causal_lane(qc, uni, lane_idx as u8, decoder, rv, m, tx).await;
                    }
                    STREAM_CLASS_BULK => {
                        if lane_idx >= max_lanes {
                            fail_bulk_or_uni_stream(
                                &qc,
                                &rv,
                                &m,
                                &tx,
                                b"invalid bulk lane index",
                                QuicDistError::ProtocolViolation {
                                    reason: format!(
                                        "invalid Stream Class 2 bulk lane index {lane_idx}"
                                    ),
                                },
                            );
                            return;
                        }
                        run_inbound_bulk_stream(
                            qc,
                            uni,
                            lane_idx as u8,
                            bulk_flags,
                            local_creation,
                            peer_creation,
                            rv,
                            m,
                            tx,
                        )
                        .await;
                    }
                    STREAM_CLASS_RAW_CAUSAL => {
                        if lane_idx >= max_lanes || seen_raw[lane_idx].swap(true, Ordering::AcqRel)
                        {
                            fail_bulk_or_uni_stream(
                                &qc,
                                &rv,
                                &m,
                                &tx,
                                b"invalid or duplicate raw causal lane stream",
                                QuicDistError::ProtocolViolation {
                                    reason: format!(
                                        "invalid or duplicate Stream Class 3 lane index {lane_idx}"
                                    ),
                                },
                            );
                            return;
                        }
                        m.active_inbound_lanes.fetch_add(1, Ordering::AcqRel);
                        run_inbound_raw_causal_lane(qc, uni, lane_idx as u8, rv, m, tx).await;
                    }
                    STREAM_CLASS_RAW_BULK => {
                        if lane_idx >= max_lanes {
                            fail_bulk_or_uni_stream(
                                &qc,
                                &rv,
                                &m,
                                &tx,
                                b"invalid raw bulk lane index",
                                QuicDistError::ProtocolViolation {
                                    reason: format!(
                                        "invalid Stream Class 4 raw bulk lane index {lane_idx}"
                                    ),
                                },
                            );
                            return;
                        }
                        run_inbound_raw_bulk_stream(qc, uni, lane_idx as u8, rv, m, tx).await;
                    }
                    other => {
                        fail_bulk_or_uni_stream(
                            &qc,
                            &rv,
                            &m,
                            &tx,
                            b"unknown unidirectional stream class",
                            QuicDistError::ProtocolViolation {
                                reason: format!(
                                    "unknown QUIC unidirectional stream class 0x{other:02x}"
                                ),
                            },
                        );
                    }
                }
            });
            task_registry.register(child.abort_handle());
        }
    })
}

fn scale_backpressure_pct_ceil(cap: usize, pct: u8) -> usize {
    let pct = usize::from(pct);
    (cap / 100) * pct + ((cap % 100) * pct).div_ceil(100)
}

fn scale_backpressure_pct_floor(cap: usize, pct: u8) -> usize {
    let pct = usize::from(pct);
    (cap / 100) * pct + ((cap % 100) * pct) / 100
}

fn update_backpressure_state(
    warned: &mut bool,
    pending: usize,
    max_bytes: usize,
    warn_pct: u8,
    recover_pct: u8,
) -> Option<DistConnectionEvent> {
    let warn_bytes = scale_backpressure_pct_ceil(max_bytes, warn_pct);
    let recover_bytes = scale_backpressure_pct_floor(max_bytes, recover_pct);
    let warn_triggered =
        (warn_bytes > 0 && pending >= warn_bytes) || (warn_bytes == 0 && pending > 0);
    if !*warned && warn_triggered {
        *warned = true;
        Some(DistConnectionEvent::BackpressureWarning {
            pending_bytes: pending,
            threshold: warn_bytes,
        })
    } else if *warned && pending <= recover_bytes {
        *warned = false;
        Some(DistConnectionEvent::BackpressureRecovered)
    } else {
        None
    }
}

fn fail_bulk_or_uni_stream(
    quinn_conn: &quinn::Connection,
    rendezvous: &BulkRendezvous,
    metrics: &SharedMetrics,
    inbound_tx: &mpsc::Sender<InboundSignal>,
    close_reason: &[u8],
    fatal_err: QuicDistError,
) {
    // Publish the initiating error BEFORE closing Quinn so sibling readers
    // woken with `LocallyClosed` cannot race ahead and claim the first-error
    // slot with a generic `QuicDistError::Read`.
    notify_transport_closed(
        metrics,
        inbound_tx,
        NodeDownReason::ConnectionClosed,
        Some(fatal_err),
    );
    rendezvous.close_all();
    quinn_conn.close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), close_reason);
}

async fn run_inbound_causal_lane(
    quinn_conn: quinn::Connection,
    mut recv: quinn::RecvStream,
    lane_idx: u8,
    mut decoder: Connection,
    rendezvous: Arc<BulkRendezvous>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) {
    let mut buf = Vec::with_capacity(8192);
    let mut scratch = [0u8; 8192];
    loop {
        let mut consumed = 0usize;
        while buf.len().saturating_sub(consumed) >= 4 {
            let unread = &buf[consumed..];
            let len_u32 = u32::from_be_bytes([unread[0], unread[1], unread[2], unread[3]]);
            let len = len_u32 as usize;
            if len > MAX_FRAME_LEN {
                let err = DistError::FrameLengthExceedsCap {
                    declared: len,
                    cap: MAX_FRAME_LEN,
                };
                let _ = inbound_tx
                    .send(InboundSignal::Event {
                        evt: DistEvent::BadFrame { source: err },
                    })
                    .await;
                quinn_conn.close(
                    quinn::VarInt::from_u32(APP_ERR_PROTOCOL),
                    b"frame exceeds cap",
                );
                return;
            }
            if unread.len() < 4 + len {
                break;
            }
            let frame = &unread[..4 + len];
            let body = &frame[4..];

            if let Some(token) = decode_bulk_ticket_body(body) {
                consumed += 4 + len;
                // Pause this lane's reader until its paired ephemeral bulk
                // stream completes: later frames on this lane stay FIFO
                // behind the bulk payload, while the other lanes' readers
                // keep running unblocked.
                match rendezvous.take_or_wait(token, lane_idx).await {
                    BulkWaitOutcome::Ready(Ok(BulkPayload::Dist(evt))) => {
                        let _ = inbound_tx.send(InboundSignal::Event { evt }).await;
                    }
                    BulkWaitOutcome::Ready(Ok(BulkPayload::Raw { .. })) => {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            b"bulk stream class mismatch",
                            QuicDistError::ProtocolViolation {
                                reason: "raw bulk stream paired with typed causal lane".to_owned(),
                            },
                        );
                        return;
                    }
                    BulkWaitOutcome::Ready(Err(err)) => {
                        let _ = inbound_tx
                            .send(InboundSignal::Event {
                                evt: DistEvent::BadFrame { source: err },
                            })
                            .await;
                        quinn_conn
                            .close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), b"bad bulk frame");
                        return;
                    }
                    BulkWaitOutcome::ProtocolViolation(reason) => {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            reason.as_bytes(),
                            QuicDistError::ProtocolViolation {
                                reason: reason.to_owned(),
                            },
                        );
                        return;
                    }
                    BulkWaitOutcome::Closed => return,
                }
                continue;
            }

            let events = decoder.feed_bytes(frame);
            consumed += 4 + len;
            for evt in events {
                let is_bad = matches!(evt, DistEvent::BadFrame { .. });
                let _ = inbound_tx.send(InboundSignal::Event { evt }).await;
                if is_bad {
                    quinn_conn.close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), b"bad dist frame");
                    return;
                }
            }
        }
        if consumed > 0 {
            buf.drain(..consumed);
        }
        match recv.read(&mut scratch).await {
            Ok(Some(n)) => {
                metrics.record_rx_bytes(n as u64);
                buf.extend_from_slice(&scratch[..n]);
            }
            Ok(None) => {
                if !buf.is_empty() || decoder.has_incomplete_fragments() {
                    if quinn_conn.close_reason().is_some() {
                        rendezvous.close_all();
                    } else {
                        let reason = if !buf.is_empty() {
                            "causal lane ended mid-frame"
                        } else {
                            "causal lane ended mid-fragmented message"
                        };
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            b"truncated causal lane frame",
                            QuicDistError::ProtocolViolation {
                                reason: reason.to_owned(),
                            },
                        );
                    }
                }
                return;
            }
            Err(e) => {
                notify_transport_closed(
                    &metrics,
                    &inbound_tx,
                    NodeDownReason::ConnectionClosed,
                    Some(QuicDistError::Read(e)),
                );
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_inbound_bulk_stream(
    quinn_conn: quinn::Connection,
    mut recv: quinn::RecvStream,
    lane_idx: u8,
    bulk_flags: DFlags,
    local_creation: u32,
    peer_creation: u32,
    rendezvous: Arc<BulkRendezvous>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) {
    let mut header = [0u8; 20];
    if let Err(e) = recv.read_exact(&mut header).await {
        if quinn_conn.close_reason().is_some() {
            rendezvous.close_all();
            return;
        }
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            b"truncated bulk stream header",
            QuicDistError::ReadExact(e),
        );
        return;
    }
    metrics.record_rx_bytes(header.len() as u64);

    let mut raw_tok = [0u8; 16];
    raw_tok.copy_from_slice(&header[..16]);
    let token = BulkTransferToken(raw_tok);
    let len = u32::from_be_bytes([header[16], header[17], header[18], header[19]]) as usize;

    if len == 0 || len > MAX_FRAME_LEN {
        let _ = inbound_tx
            .send(InboundSignal::Event {
                evt: DistEvent::BadFrame {
                    source: DistError::FrameLengthExceedsCap {
                        declared: len,
                        cap: MAX_FRAME_LEN,
                    },
                },
            })
            .await;
        rendezvous.close_all();
        quinn_conn.close(
            quinn::VarInt::from_u32(APP_ERR_PROTOCOL),
            b"invalid bulk frame length",
        );
        return;
    }

    if len.saturating_add(4) > rendezvous.max_inflight_bytes {
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            b"bulk frame exceeds max_inflight_bulk_bytes",
            QuicDistError::ProtocolViolation {
                reason: format!(
                    "inbound bulk frame ({len} B) exceeds max_inflight_bulk_bytes ({} B)",
                    rendezvous.max_inflight_bytes
                ),
            },
        );
        return;
    }

    // Read incrementally in bounded `<= 64 KiB` chunks while reserving from the
    // connection-wide `BulkRendezvous` byte budget so an unverified `len` prefix
    // never pre-allocates `64 MiB` up front.
    let mut lease = BulkByteLease::new(Arc::clone(&rendezvous));
    match lease.try_grow(4) {
        Ok(()) => {}
        Err(BulkReserveErr::Closed) => return,
        Err(BulkReserveErr::BudgetExceeded(reason)) => {
            fail_bulk_or_uni_stream(
                &quinn_conn,
                &rendezvous,
                &metrics,
                &inbound_tx,
                reason.as_bytes(),
                QuicDistError::ProtocolViolation {
                    reason: reason.to_owned(),
                },
            );
            return;
        }
    }

    let total_frame_len = 4 + len;
    let mut frame = Vec::with_capacity(4 + len.min(BULK_READ_CHUNK));
    frame.extend_from_slice(&header[16..20]);
    let mut scratch = vec![0u8; len.min(BULK_READ_CHUNK)];

    while frame.len() < total_frame_len {
        let remaining = total_frame_len - frame.len();
        let want = remaining.min(scratch.len());
        match recv.read(&mut scratch[..want]).await {
            Ok(Some(0)) | Ok(None) => {
                if quinn_conn.close_reason().is_some() {
                    rendezvous.close_all();
                    return;
                }
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"truncated bulk stream body",
                    QuicDistError::ProtocolViolation {
                        reason: "ephemeral bulk stream ended before declared frame length"
                            .to_owned(),
                    },
                );
                return;
            }
            Ok(Some(n)) => {
                match lease.try_grow(n) {
                    Ok(()) => {}
                    Err(BulkReserveErr::Closed) => return,
                    Err(BulkReserveErr::BudgetExceeded(reason)) => {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            reason.as_bytes(),
                            QuicDistError::ProtocolViolation {
                                reason: reason.to_owned(),
                            },
                        );
                        return;
                    }
                }
                metrics.record_rx_bytes(n as u64);
                if frame.capacity() - frame.len() < n {
                    let next_remaining = total_frame_len - (frame.len() + n);
                    frame.reserve(n + next_remaining.min(BULK_READ_CHUNK));
                }
                frame.extend_from_slice(&scratch[..n]);
            }
            Err(e) => {
                if quinn_conn.close_reason().is_some() {
                    rendezvous.close_all();
                    return;
                }
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"bulk stream read error",
                    QuicDistError::Read(e),
                );
                return;
            }
        }
    }

    // Dedicated ephemeral bulk streams carry exactly one frame followed by FIN.
    // Confirm the stream ended cleanly at the frame boundary before committing.
    let mut trailing = [0u8; 1];
    match recv.read(&mut trailing).await {
        Ok(None) => {}
        Ok(Some(_)) => {
            fail_bulk_or_uni_stream(
                &quinn_conn,
                &rendezvous,
                &metrics,
                &inbound_tx,
                b"trailing bytes on bulk stream",
                QuicDistError::ProtocolViolation {
                    reason: "ephemeral bulk stream carried trailing bytes after frame".to_owned(),
                },
            );
            return;
        }
        Err(e) => {
            if quinn_conn.close_reason().is_some() {
                rendezvous.close_all();
                return;
            }
            fail_bulk_or_uni_stream(
                &quinn_conn,
                &rendezvous,
                &metrics,
                &inbound_tx,
                b"bulk stream end-of-stream read error",
                QuicDistError::Read(e),
            );
            return;
        }
    }

    let mut decoder = Connection::establish(bulk_flags, local_creation, peer_creation);
    let mut events = decoder.feed_bytes(&frame);
    let outcome = match events.pop() {
        Some(DistEvent::BadFrame { source }) => Err(source),
        Some(evt) => {
            metrics
                .bulk_transfers_received
                .fetch_add(1, Ordering::AcqRel);
            Ok(BulkPayload::Dist(evt))
        }
        None => Err(DistError::BadFraming {
            reason: "ephemeral bulk stream carried incomplete distribution frame",
        }),
    };

    if let Err(reason) = rendezvous.complete(token, lane_idx, outcome, lease) {
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            reason.as_bytes(),
            QuicDistError::ProtocolViolation {
                reason: reason.to_owned(),
            },
        );
    }
}

async fn run_inbound_raw_causal_lane(
    quinn_conn: quinn::Connection,
    mut recv: quinn::RecvStream,
    lane_idx: u8,
    rendezvous: Arc<BulkRendezvous>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) {
    let mut buf = Vec::with_capacity(8192);
    let mut scratch = [0u8; 8192];
    loop {
        let mut consumed = 0usize;
        while buf.len().saturating_sub(consumed) >= 4 {
            let unread = &buf[consumed..];
            let len_u32 = u32::from_be_bytes([unread[0], unread[1], unread[2], unread[3]]);
            let len = len_u32 as usize;
            if len == 0 || len > MAX_FRAME_LEN + 1 {
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"raw causal frame length out of bounds",
                    QuicDistError::ProtocolViolation {
                        reason: format!("invalid raw causal lane frame length {len}"),
                    },
                );
                return;
            }
            if unread.len() < 4 + len {
                break;
            }
            let body = &unread[4..4 + len];
            consumed += 4 + len;

            if let Some(token) = decode_bulk_ticket_body(body) {
                match rendezvous.take_or_wait(token, lane_idx).await {
                    BulkWaitOutcome::Ready(Ok(BulkPayload::Raw { class, body })) => {
                        let _ = inbound_tx
                            .send(InboundSignal::RawFrame {
                                lane: lane_idx,
                                class,
                                body,
                            })
                            .await;
                    }
                    BulkWaitOutcome::Ready(Ok(BulkPayload::Dist(_))) => {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            b"bulk stream class mismatch",
                            QuicDistError::ProtocolViolation {
                                reason: "typed bulk stream paired with raw causal lane".to_owned(),
                            },
                        );
                        return;
                    }
                    BulkWaitOutcome::Ready(Err(err)) => {
                        let _ = inbound_tx
                            .send(InboundSignal::Event {
                                evt: DistEvent::BadFrame { source: err },
                            })
                            .await;
                        quinn_conn
                            .close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), b"bad bulk frame");
                        return;
                    }
                    BulkWaitOutcome::ProtocolViolation(reason) => {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            reason.as_bytes(),
                            QuicDistError::ProtocolViolation {
                                reason: reason.to_owned(),
                            },
                        );
                        return;
                    }
                    BulkWaitOutcome::Closed => return,
                }
                continue;
            }

            let Some(class) = QuicFrameClass::from_wire(body[0]) else {
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"invalid raw frame class tag",
                    QuicDistError::ProtocolViolation {
                        reason: format!("invalid raw frame class tag 0x{:02x}", body[0]),
                    },
                );
                return;
            };
            if body.len() < 2 {
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"empty raw frame body",
                    QuicDistError::ProtocolViolation {
                        reason: "empty raw causal frame body".to_owned(),
                    },
                );
                return;
            }
            let _ = inbound_tx
                .send(InboundSignal::RawFrame {
                    lane: lane_idx,
                    class,
                    body: body[1..].to_vec(),
                })
                .await;
        }
        if consumed > 0 {
            buf.drain(..consumed);
        }
        match recv.read(&mut scratch).await {
            Ok(Some(n)) => {
                metrics.record_rx_bytes(n as u64);
                buf.extend_from_slice(&scratch[..n]);
            }
            Ok(None) => {
                if !buf.is_empty() {
                    if quinn_conn.close_reason().is_some() {
                        rendezvous.close_all();
                    } else {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            b"truncated raw causal lane frame",
                            QuicDistError::ProtocolViolation {
                                reason: "raw causal lane ended mid-frame".to_owned(),
                            },
                        );
                    }
                }
                return;
            }
            Err(e) => {
                notify_transport_closed(
                    &metrics,
                    &inbound_tx,
                    NodeDownReason::ConnectionClosed,
                    Some(QuicDistError::Read(e)),
                );
                return;
            }
        }
    }
}

async fn run_inbound_raw_bulk_stream(
    quinn_conn: quinn::Connection,
    mut recv: quinn::RecvStream,
    lane_idx: u8,
    rendezvous: Arc<BulkRendezvous>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) {
    let mut header = [0u8; 21];
    if let Err(e) = recv.read_exact(&mut header).await {
        if quinn_conn.close_reason().is_some() {
            rendezvous.close_all();
            return;
        }
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            b"truncated raw bulk stream header",
            QuicDistError::ReadExact(e),
        );
        return;
    }
    metrics.record_rx_bytes(header.len() as u64);

    let mut raw_tok = [0u8; 16];
    raw_tok.copy_from_slice(&header[..16]);
    let token = BulkTransferToken(raw_tok);
    let Some(class) = QuicFrameClass::from_wire(header[16]) else {
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            b"invalid raw bulk frame class tag",
            QuicDistError::ProtocolViolation {
                reason: format!("invalid raw bulk frame class tag 0x{:02x}", header[16]),
            },
        );
        return;
    };
    let len = u32::from_be_bytes([header[17], header[18], header[19], header[20]]) as usize;

    if len == 0 || len > MAX_FRAME_LEN {
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            b"invalid raw bulk frame length",
            QuicDistError::ProtocolViolation {
                reason: format!("invalid raw bulk frame length {len}"),
            },
        );
        return;
    }
    if len.saturating_add(4) > rendezvous.max_inflight_bytes {
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            b"raw bulk frame exceeds max_inflight_bulk_bytes",
            QuicDistError::ProtocolViolation {
                reason: format!(
                    "inbound raw bulk frame ({len} B) exceeds max_inflight_bulk_bytes ({} B)",
                    rendezvous.max_inflight_bytes
                ),
            },
        );
        return;
    }

    let mut lease = BulkByteLease::new(Arc::clone(&rendezvous));
    match lease.try_grow(4) {
        Ok(()) => {}
        Err(BulkReserveErr::Closed) => return,
        Err(BulkReserveErr::BudgetExceeded(reason)) => {
            fail_bulk_or_uni_stream(
                &quinn_conn,
                &rendezvous,
                &metrics,
                &inbound_tx,
                reason.as_bytes(),
                QuicDistError::ProtocolViolation {
                    reason: reason.to_owned(),
                },
            );
            return;
        }
    }

    let mut body = Vec::with_capacity(len.min(BULK_READ_CHUNK));
    let mut scratch = vec![0u8; len.min(BULK_READ_CHUNK)];
    while body.len() < len {
        let want = (len - body.len()).min(scratch.len());
        match recv.read(&mut scratch[..want]).await {
            Ok(Some(0)) | Ok(None) => {
                if quinn_conn.close_reason().is_some() {
                    rendezvous.close_all();
                    return;
                }
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"truncated raw bulk stream body",
                    QuicDistError::ProtocolViolation {
                        reason: "raw bulk stream ended before declared length".to_owned(),
                    },
                );
                return;
            }
            Ok(Some(n)) => {
                match lease.try_grow(n) {
                    Ok(()) => {}
                    Err(BulkReserveErr::Closed) => return,
                    Err(BulkReserveErr::BudgetExceeded(reason)) => {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            reason.as_bytes(),
                            QuicDistError::ProtocolViolation {
                                reason: reason.to_owned(),
                            },
                        );
                        return;
                    }
                }
                metrics.record_rx_bytes(n as u64);
                if body.capacity() - body.len() < n {
                    let next_remaining = len - (body.len() + n);
                    body.reserve(n + next_remaining.min(BULK_READ_CHUNK));
                }
                body.extend_from_slice(&scratch[..n]);
            }
            Err(e) => {
                if quinn_conn.close_reason().is_some() {
                    rendezvous.close_all();
                    return;
                }
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"raw bulk stream read error",
                    QuicDistError::Read(e),
                );
                return;
            }
        }
    }

    let mut trailing = [0u8; 1];
    match recv.read(&mut trailing).await {
        Ok(None) => {}
        Ok(Some(_)) => {
            fail_bulk_or_uni_stream(
                &quinn_conn,
                &rendezvous,
                &metrics,
                &inbound_tx,
                b"trailing bytes on raw bulk stream",
                QuicDistError::ProtocolViolation {
                    reason: "raw bulk stream carried trailing bytes after frame".to_owned(),
                },
            );
            return;
        }
        Err(e) => {
            if quinn_conn.close_reason().is_some() {
                rendezvous.close_all();
                return;
            }
            fail_bulk_or_uni_stream(
                &quinn_conn,
                &rendezvous,
                &metrics,
                &inbound_tx,
                b"raw bulk stream end-of-stream read error",
                QuicDistError::Read(e),
            );
            return;
        }
    }

    metrics
        .bulk_transfers_received
        .fetch_add(1, Ordering::AcqRel);
    if let Err(reason) =
        rendezvous.complete(token, lane_idx, Ok(BulkPayload::Raw { class, body }), lease)
    {
        fail_bulk_or_uni_stream(
            &quinn_conn,
            &rendezvous,
            &metrics,
            &inbound_tx,
            reason.as_bytes(),
            QuicDistError::ProtocolViolation {
                reason: reason.to_owned(),
            },
        );
    }
}

#[cfg(test)]
mod connection_unit_tests {
    use super::*;

    /// Dropping a `SyncEpochGuard` immediately removes its epoch entry from
    /// the pending waiter map, leaving unrelated epochs intact.
    ///
    /// Fail-when-reverted: without the drop guard, a cancelled `sync_epoch`
    /// future leaves its entry behind until the next wait or connection close.
    #[test]
    fn sync_epoch_guard_removes_entry_on_drop() {
        let waiters: EpochWaiterMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx1, _rx1) = oneshot::channel();
        let (tx2, _rx2) = oneshot::channel();
        {
            let mut map = waiters.lock().unwrap();
            map.entry(1).or_default().push(tx1);
            map.entry(2).or_default().push(tx2);
        }

        {
            let _guard = SyncEpochGuard {
                waiters: Arc::clone(&waiters),
                epoch: 1,
            };
            assert!(waiters.lock().unwrap().contains_key(&1));
        }

        let map = waiters.lock().unwrap();
        assert!(
            !map.contains_key(&1),
            "dropped SyncEpochGuard must immediately remove epoch 1"
        );
        assert!(map.contains_key(&2), "live epoch 2 must remain intact");
    }

    /// `notify_transport_closed` records the fatal reason and error in
    /// `SharedMetrics` before attempting a non-blocking `try_send`, so a full
    /// bounded ingress channel neither blocks the worker nor loses the cause.
    ///
    /// Fail-when-reverted: blocking `inbound_tx.send().await` on a full
    /// channel would deadlock, and recording only inside `ingest_signal` would
    /// lose the fatal reason and error when `try_send` drops on full.
    #[test]
    fn notify_transport_closed_is_nonblocking_on_full_channel_and_preserves_cause() {
        let metrics = SharedMetrics::new(Instant::now(), 0, 1);
        let (tx, _rx) = mpsc::channel(1);
        tx.try_send(InboundSignal::Event {
            evt: DistEvent::Tick,
        })
        .expect("fill capacity 1");

        notify_transport_closed(
            &metrics,
            &tx,
            NodeDownReason::NetTickTimeout,
            Some(QuicDistError::ProtocolViolation {
                reason: "full-channel test".to_owned(),
            }),
        );

        assert!(metrics.fatal_transport_closed.load(Ordering::Acquire));
        assert!(matches!(
            metrics.take_close_reason(),
            NodeDownReason::NetTickTimeout
        ));
        assert!(matches!(
            metrics.take_fatal_write(),
            Some(QuicDistError::ProtocolViolation { .. })
        ));
    }

    /// The inbound bulk byte-budget owner admits the first reservation under
    /// the cap and refuses the one that crosses it.
    ///
    /// Fail-when-reverted: a lease that admitted every reservation (or
    /// refused the first) would either exhaust memory on unverified length
    /// prefixes or reject legitimate single bulk transfers; the cumulative
    /// transport fixture depends on exactly this boundary.
    #[test]
    fn bulk_byte_budget_admits_the_first_reservation_and_refuses_the_overflow() {
        let rendezvous = BulkRendezvous::new(64 * 1024);
        let mut first = BulkByteLease::new(Arc::clone(&rendezvous));
        first
            .try_grow(40 * 1024)
            .expect("the first 40 KiB reservation is under the 64 KiB budget");

        let mut second = BulkByteLease::new(Arc::clone(&rendezvous));
        match second.try_grow(40 * 1024) {
            Err(BulkReserveErr::BudgetExceeded(reason)) => {
                assert_eq!(
                    reason, "inbound ephemeral bulk byte budget exceeded",
                    "the cumulative refusal must name the byte budget"
                );
            }
            other => panic!("expected BudgetExceeded, got {other:?}"),
        }
        // Releasing the first lease frees its reservation for the next
        // transfer.
        drop(first);
        let mut third = BulkByteLease::new(Arc::clone(&rendezvous));
        third
            .try_grow(40 * 1024)
            .expect("a reservation after the first lease is released is admitted again");
    }

    /// Saturating deadline helpers never panic on `Duration::MAX`.
    #[test]
    fn saturating_deadlines_never_overflow_on_duration_max() {
        let now = Instant::now();
        let d = saturating_deadline(now, Duration::MAX);
        assert!(d > now);

        let tnow = time::Instant::now();
        let td = saturating_tokio_deadline(tnow, Duration::MAX);
        assert!(td > tnow);
    }

    /// `close()` awaits `LaneWriteCmd::Finish(done)` within its shared bounded
    /// window before returning to `abort_all()`, even when Stream 0 `Goaway`
    /// completes immediately, and still respects the window if a lane stalls.
    ///
    /// Fail-when-reverted: without awaiting lane finish acknowledgements,
    /// `await_close_barriers` returns as soon as `Goaway` completes, before the
    /// lane writer finishes its queued frames.
    #[::tokio::test]
    async fn close_barriers_await_lane_finish_and_bound_stalled_lanes() {
        let (lane_tx, mut lane_rx) = mpsc::unbounded_channel();
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let lane_finished = Arc::new(AtomicBool::new(false));
        let lane_finished_task = Arc::clone(&lane_finished);

        let lane_task = ::tokio::spawn(async move {
            if let Some(LaneWriteCmd::Finish(done)) = lane_rx.recv().await {
                time::sleep(Duration::from_millis(25)).await;
                lane_finished_task.store(true, Ordering::Release);
                let _ = done.send(());
            }
        });
        let ctrl_task = ::tokio::spawn(async move {
            if let Some(ControlWriteCmd::Goaway(done)) = ctrl_rx.recv().await {
                let _ = done.send(());
            }
        });

        let mut lanes = vec![Some(OutboundLaneSlot {
            encoder: Connection::establish(DFlags::default(), 1, 1),
            tx: lane_tx,
        })];
        let mut raw_lanes: Vec<Option<RawOutboundLaneSlot>> = Vec::new();
        await_close_barriers(
            &mut lanes,
            &mut raw_lanes,
            &ctrl_tx,
            Duration::from_millis(250),
        )
        .await;
        assert!(
            lane_finished.load(Ordering::Acquire),
            "close must await LaneWriteCmd::Finish before abort_all"
        );
        let _ = lane_task.await;
        let _ = ctrl_task.await;

        // A stalled lane never blocks `close` past its bounded window.
        let (stalled_tx, _stalled_rx) = mpsc::unbounded_channel();
        let (ctrl_tx2, mut ctrl_rx2) = mpsc::unbounded_channel();
        let ctrl_task2 = ::tokio::spawn(async move {
            if let Some(ControlWriteCmd::Goaway(done)) = ctrl_rx2.recv().await {
                let _ = done.send(());
            }
        });
        let mut stalled_lanes = vec![Some(OutboundLaneSlot {
            encoder: Connection::establish(DFlags::default(), 1, 1),
            tx: stalled_tx,
        })];
        let mut raw_lanes2: Vec<Option<RawOutboundLaneSlot>> = Vec::new();
        let started = Instant::now();
        await_close_barriers(
            &mut stalled_lanes,
            &mut raw_lanes2,
            &ctrl_tx2,
            Duration::from_millis(30),
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "stalled lane must remain bounded by close timeout"
        );
        let _ = ctrl_task2.await;
    }

    #[test]
    fn scale_backpressure_pct_separates_warning_and_recovery_without_oscillation() {
        assert_eq!(scale_backpressure_pct_ceil(50, 50), 25);
        assert_eq!(scale_backpressure_pct_floor(50, 25), 12);
        assert_eq!(scale_backpressure_pct_ceil(1, 50), 1);
        assert_eq!(scale_backpressure_pct_floor(1, 25), 0);
        // Must not overflow on usize::MAX.
        assert!(scale_backpressure_pct_ceil(usize::MAX, 99) > usize::MAX / 2);
        assert!(scale_backpressure_pct_floor(usize::MAX, 98) > usize::MAX / 2);

        // 2-byte watermark with 75%/60% must keep warning > recovery and never
        // alternate warning and recovery at unchanged occupancy 1.
        assert_eq!(scale_backpressure_pct_ceil(2, 75), 2);
        assert_eq!(scale_backpressure_pct_floor(2, 60), 1);
        let mut warned = false;
        assert!(update_backpressure_state(&mut warned, 1, 2, 75, 60).is_none());
        assert!(!warned);
        assert!(update_backpressure_state(&mut warned, 1, 2, 75, 60).is_none());
        assert!(!warned);

        assert!(matches!(
            update_backpressure_state(&mut warned, 2, 2, 75, 60),
            Some(DistConnectionEvent::BackpressureWarning {
                pending_bytes: 2,
                threshold: 2
            })
        ));
        assert!(warned);
        assert!(update_backpressure_state(&mut warned, 2, 2, 75, 60).is_none());
        assert!(warned);

        assert!(matches!(
            update_backpressure_state(&mut warned, 1, 2, 75, 60),
            Some(DistConnectionEvent::BackpressureRecovered)
        ));
        assert!(!warned);
        assert!(update_backpressure_state(&mut warned, 1, 2, 75, 60).is_none());
        assert!(!warned);

        // Every valid (warn_pct > recover_pct) keeps warn_bytes > recover_bytes
        // across small watermarks.
        for cap in 1..=64 {
            for recover in 1u8..99 {
                let warn = recover + 1;
                assert!(
                    scale_backpressure_pct_ceil(cap, warn)
                        > scale_backpressure_pct_floor(cap, recover),
                    "expected warn > recover for cap={cap}, warn={warn}, recover={recover}"
                );
            }
        }
    }

    /// Recording an initiating `ProtocolViolation` locks in the first-error
    /// slot atomically so a later sibling `LocallyClosed` read error cannot
    /// overwrite it even after the initiating error is consumed.
    #[test]
    fn shared_metrics_first_recorded_close_wins_atomically() {
        let metrics = SharedMetrics::new(Instant::now(), 0, 1);

        // Clean GOAWAY (no fatal error) must not be upgraded later into a Read error.
        metrics.record_transport_closed(NodeDownReason::ConnectionClosed, None);
        metrics.record_transport_closed(
            NodeDownReason::NetTickTimeout,
            Some(QuicDistError::ProtocolViolation {
                reason: "late sibling".to_owned(),
            }),
        );
        assert!(metrics.fatal_transport_closed.load(Ordering::Acquire));
        assert!(matches!(
            metrics.take_close_reason(),
            NodeDownReason::ConnectionClosed
        ));
        assert!(metrics.take_fatal_write().is_none());
    }

    #[::tokio::test]
    async fn bulk_rendezvous_enforces_lane_match_and_reports_duplicate_waiter() {
        // Ready-first with mismatched lane fails with ProtocolViolation.
        let rv = BulkRendezvous::new(4096);
        let tok = BulkTransferToken::new(1, 1);
        let lease = BulkByteLease::new(Arc::clone(&rv));
        rv.complete(tok, 3, Ok(BulkPayload::Dist(DistEvent::Tick)), lease)
            .expect("store ready");
        assert!(matches!(
            rv.take_or_wait(tok, 5).await,
            BulkWaitOutcome::ProtocolViolation(_)
        ));

        // Wait-first with mismatched lane fails in complete().
        let rv2 = BulkRendezvous::new(4096);
        let tok2 = BulkTransferToken::new(1, 2);
        let rv2_wait = Arc::clone(&rv2);
        let waiter = ::tokio::spawn(async move { rv2_wait.take_or_wait(tok2, 2).await });
        ::tokio::task::yield_now().await;
        let lease2 = BulkByteLease::new(Arc::clone(&rv2));
        assert!(
            rv2.complete(tok2, 4, Ok(BulkPayload::Dist(DistEvent::Tick)), lease2)
                .is_err()
        );
        assert!(matches!(waiter.await.unwrap(), BulkWaitOutcome::Closed));

        // Duplicate waiter on same token reports ProtocolViolation.
        let rv3 = BulkRendezvous::new(4096);
        let tok3 = BulkTransferToken::new(1, 3);
        let rv3_wait = Arc::clone(&rv3);
        let first = ::tokio::spawn(async move { rv3_wait.take_or_wait(tok3, 1).await });
        ::tokio::task::yield_now().await;
        assert!(matches!(
            rv3.take_or_wait(tok3, 1).await,
            BulkWaitOutcome::ProtocolViolation(_)
        ));
        assert!(matches!(first.await.unwrap(), BulkWaitOutcome::Closed));
    }

    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bulk_dispatch_on_closed_causal_lane_rolls_back_bytes_and_spawns_no_writer() {
        use crate::tokio::quic::{
            QuicAcceptOptions, QuicConnectOptions, TlsServerConfig, TlsServerMode,
            bind_without_epmd, connect_at,
        };
        use crate::{HandshakeIdentity, HandshakeRole};
        use erly_etf::Term;
        use erly_symbols::{Atom, Pid};
        use rustls::pki_types::PrivateKeyDer;

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let cert_der = cert.cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());

        let server_id = HandshakeIdentity::new(
            NodeName::parse("n1@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let client_id = HandshakeIdentity::new(
            NodeName::parse("n2@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        );

        let mut accept_opts = QuicAcceptOptions {
            tls: TlsServerConfig {
                mode: TlsServerMode::Insecure,
                server_cert_chain: vec![cert_der],
                server_private_key: key_der,
                allowed_versions: vec![&rustls::version::TLS13],
                ocsp_response: None,
            },
            ..Default::default()
        };
        accept_opts.transport.bulk_threshold_bytes = 1024;

        let mut listener = bind_without_epmd(
            &server_id,
            "cookie",
            "127.0.0.1:0".parse().unwrap(),
            accept_opts,
        )
        .await
        .unwrap();
        let addr = listener.local_addr();

        let mut connect_opts = QuicConnectOptions::default();
        connect_opts.transport.bulk_threshold_bytes = 1024;

        let accept_task = ::tokio::spawn(async move { listener.accept().await.unwrap() });
        let mut client_conn = connect_at(
            addr,
            &client_id,
            &server_id.node_name,
            "cookie",
            &connect_opts,
        )
        .await
        .unwrap();
        let server_conn = accept_task.await.unwrap();

        let bulk_msg = DistMessage::Send {
            to: Pid::new(Atom::from_static("n1@127.0.0.1"), 42, 0, 1),
            message: Term::Binary(vec![0x7Au8; 2048]),
            trace_token: None,
        };
        let lane = causal_lane_for(&bulk_msg, client_conn.causal_lanes);

        // Install a closed causal lane slot (receiver dropped immediately).
        let (closed_tx, closed_rx) = mpsc::unbounded_channel();
        drop(closed_rx);
        client_conn.outbound_lanes[lane] = Some(OutboundLaneSlot {
            encoder: Connection::establish(client_conn.negotiated_flags, 1, 1),
            tx: closed_tx,
        });

        let tasks_before = {
            let mut handles = client_conn.task_registry.handles.lock().unwrap();
            handles.retain(|h| !h.is_finished());
            handles.len()
        };
        assert_eq!(client_conn.pending_write_bytes(), 0);

        let err = client_conn
            .dispatch_outbound(bulk_msg.clone(), false)
            .expect_err("bulk dispatch on closed causal lane must return Closed");
        assert!(
            matches!(err, QuicDistError::Closed),
            "expected QuicDistError::Closed, got {err:?}"
        );
        assert_eq!(
            client_conn.pending_write_bytes(),
            0,
            "pending_write_bytes must roll back to 0 when causal ticket send fails"
        );
        assert_eq!(
            client_conn.task_registry.handles.lock().unwrap().len(),
            tasks_before,
            "failed bulk dispatch must not register an ephemeral bulk writer task"
        );
        assert_eq!(client_conn.stats().bulk_transfers_sent, 0);

        // Also verify through the `AsyncAdapter::enqueue` entry point.
        let enqueue_err = client_conn
            .enqueue(bulk_msg)
            .expect_err("bulk enqueue on closed causal lane must return Fatal(Closed)");
        assert!(
            matches!(enqueue_err, EnqueueError::Fatal(QuicDistError::Closed)),
            "expected EnqueueError::Fatal(QuicDistError::Closed), got {enqueue_err:?}"
        );
        assert_eq!(client_conn.pending_write_bytes(), 0);
        assert_eq!(
            client_conn.task_registry.handles.lock().unwrap().len(),
            tasks_before
        );

        client_conn.close().await.unwrap();
        server_conn.close().await.unwrap();
    }

    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stalled_same_node_dial_does_not_block_healthy_short_budget_dial() {
        use crate::tokio::quic::{
            QuicAcceptOptions, QuicClientEndpoint, QuicConnectOptions, TlsServerConfig,
            TlsServerMode, bind_without_epmd,
        };
        use crate::{HandshakeIdentity, HandshakeRole};
        use rustls::pki_types::PrivateKeyDer;

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let cert_der = cert.cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());

        let server_id = HandshakeIdentity::new(
            NodeName::parse("n1@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let client_id = HandshakeIdentity::new(
            NodeName::parse("n2@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        );

        let accept_opts = QuicAcceptOptions {
            tls: TlsServerConfig {
                mode: TlsServerMode::Insecure,
                server_cert_chain: vec![cert_der],
                server_private_key: key_der,
                allowed_versions: vec![&rustls::version::TLS13],
                ocsp_response: None,
            },
            ..Default::default()
        };
        let mut listener = bind_without_epmd(
            &server_id,
            "cookie",
            "127.0.0.1:0".parse().unwrap(),
            accept_opts,
        )
        .await
        .unwrap();
        let live_addr = listener.local_addr();
        let accept_task = ::tokio::spawn(async move { listener.accept().await.unwrap() });

        let blackhole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();

        let endpoint = QuicClientEndpoint::bind("127.0.0.1:0".parse().unwrap()).unwrap();

        let slow_opts = QuicConnectOptions {
            connect_timeout: Duration::from_secs(5),
            ..Default::default()
        };
        let ep_slow = endpoint.clone();
        let cid_slow = client_id.clone();
        let peer_slow = server_id.node_name.clone();
        let slow_dial = ::tokio::spawn(async move {
            ep_slow
                .connect_at(blackhole_addr, &cid_slow, &peer_slow, "cookie", &slow_opts)
                .await
        });

        // Give the blackhole dial a moment to acquire the cached entry's gate.
        ::tokio::time::sleep(Duration::from_millis(40)).await;

        let fast_opts = QuicConnectOptions {
            connect_timeout: Duration::from_millis(500),
            ..Default::default()
        };
        let mut client_conn = endpoint
            .connect_at(
                live_addr,
                &client_id,
                &server_id.node_name,
                "cookie",
                &fast_opts,
            )
            .await
            .expect("contended healthy dial must succeed without waiting on stalled dial");
        let server_conn = accept_task.await.unwrap();

        // Also verify canonical close-reason preservation when a worker records
        // NetTickTimeout before a secondary PeerGoaway signal is ingested.
        client_conn
            .metrics
            .record_transport_closed(NodeDownReason::NetTickTimeout, None);
        client_conn.ingest_signal(InboundSignal::PeerGoaway);
        assert!(matches!(
            client_conn.event_queue.front(),
            Some(QuicInboundFrame::Dist(DistEvent::Closed {
                reason: NodeDownReason::NetTickTimeout
            }))
        ));

        let rv = BulkRendezvous::new(16);
        let mut lease = BulkByteLease::new(Arc::clone(&rv));
        assert!(matches!(
            lease.try_grow(32),
            Err(BulkReserveErr::BudgetExceeded(_))
        ));
        rv.close_all();
        assert!(matches!(lease.try_grow(4), Err(BulkReserveErr::Closed)));

        slow_dial.abort();
        drop(blackhole);
        client_conn.close().await.unwrap();
        server_conn.close().await.unwrap();
    }
}
