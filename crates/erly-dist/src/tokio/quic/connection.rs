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
    STREAM_CLASS_BULK, STREAM_CLASS_CAUSAL, TAG_CTRL_EPOCH_ACK, TAG_CTRL_EPOCH_SYNC,
    TAG_CTRL_GOAWAY, causal_lane_for, decode_bulk_ticket_body, encode_bulk_ticket_frame,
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
    pub session_resumed: bool,
    /// Whether the initiator transmitted `send_name` in `0-RTT` early data.
    pub used_0rtt_handshake: bool,
    /// Current remote UDP socket address observed by QUIC (reflects NAT / port
    /// rebinding).
    pub remote_address: SocketAddr,
}

enum InboundSignal {
    Event {
        evt: DistEvent,
        wire_bytes: usize,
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

enum BulkSlotEntry {
    Ready {
        outcome: Result<(DistEvent, usize), DistError>,
        reserved_bytes: usize,
    },
    Waiting(oneshot::Sender<Result<(DistEvent, usize), DistError>>),
}

struct BulkRendezvousInner {
    closed: bool,
    inflight_bytes: usize,
    slots: HashMap<BulkTransferToken, BulkSlotEntry>,
}

/// Thread-safe rendezvous table pairing Stream Class 2 ephemeral bulk streams
/// with their `16 B` [`BulkTransferToken`] tickets on Stream Class 1 causal
/// lanes, enforcing a connection-wide `max_inflight_bytes` memory budget across
/// active bulk reads and unclaimed `Ready` entries.
struct BulkRendezvous {
    max_inflight_bytes: usize,
    inner: Mutex<BulkRendezvousInner>,
}

struct BulkByteLease {
    rendezvous: Arc<BulkRendezvous>,
    reserved: usize,
}

impl BulkByteLease {
    fn new(rendezvous: Arc<BulkRendezvous>) -> Self {
        Self {
            rendezvous,
            reserved: 0,
        }
    }

    fn try_grow(&mut self, add: usize) -> Result<(), &'static str> {
        let mut guard = self
            .rendezvous
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            return Err("bulk rendezvous closed");
        }
        let next = guard
            .inflight_bytes
            .checked_add(add)
            .filter(|&n| n <= self.rendezvous.max_inflight_bytes)
            .ok_or("inbound ephemeral bulk byte budget exceeded")?;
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
        outcome: Result<(DistEvent, usize), DistError>,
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
            Some(BulkSlotEntry::Waiting(waiter)) => {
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
                        outcome,
                        reserved_bytes,
                    },
                );
                Ok(())
            }
        }
    }

    async fn take_or_wait(
        &self,
        token: BulkTransferToken,
    ) -> Option<Result<(DistEvent, usize), DistError>> {
        let rx = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.closed {
                return None;
            }
            match guard.slots.remove(&token) {
                Some(BulkSlotEntry::Ready {
                    outcome,
                    reserved_bytes,
                }) => {
                    guard.inflight_bytes = guard.inflight_bytes.saturating_sub(reserved_bytes);
                    return Some(outcome);
                }
                Some(BulkSlotEntry::Waiting(_)) => {
                    guard.closed = true;
                    guard.inflight_bytes = 0;
                    guard.slots.clear();
                    return None;
                }
                None => {
                    let (tx, rx) = oneshot::channel();
                    guard.slots.insert(token, BulkSlotEntry::Waiting(tx));
                    rx
                }
            }
        };
        rx.await.ok()
    }
}

struct SharedMetrics {
    pending_write_bytes: AtomicUsize,
    flushed_since_last_check: AtomicUsize,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
    active_inbound_lanes: AtomicUsize,
    bulk_transfers_received: AtomicU64,
    fatal_transport_closed: AtomicBool,
    fatal_close_reason: Mutex<Option<NodeDownReason>>,
    fatal_write_error: Mutex<Option<QuicDistError>>,
}

impl SharedMetrics {
    fn record_transport_closed(&self, reason: NodeDownReason, fatal_err: Option<QuicDistError>) {
        self.fatal_transport_closed.store(true, Ordering::Release);
        {
            let mut guard = self
                .fatal_close_reason
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_none() {
                *guard = Some(reason);
            }
        }
        if let Some(err) = fatal_err {
            let mut guard = self
                .fatal_write_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_none() {
                *guard = Some(err);
            }
        }
    }

    fn take_close_reason(&self) -> NodeDownReason {
        self.fatal_close_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or(NodeDownReason::ConnectionClosed)
    }

    fn take_fatal_write(&self) -> Option<QuicDistError> {
        self.fatal_write_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
    bulk_encoder: Connection,
    ctrl_tx: mpsc::UnboundedSender<ControlWriteCmd>,
    inbound_rx: mpsc::Receiver<InboundSignal>,
    inbound_tx_weak: mpsc::Sender<InboundSignal>,
    metrics: Arc<SharedMetrics>,
    rendezvous: Arc<BulkRendezvous>,
    task_registry: Arc<TaskRegistry>,

    event_queue: VecDeque<DistEvent>,
    lifecycle_queue: VecDeque<DistConnectionEvent>,
    closed_signaled: bool,
    post_close_failed: bool,
    messages_sent: u64,
    messages_received: u64,
    ticks_sent: u64,
    ticks_received: u64,
    bulk_transfers_sent: u64,
    last_write_at: Instant,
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

        let metrics = Arc::new(SharedMetrics {
            pending_write_bytes: AtomicUsize::new(0),
            flushed_since_last_check: AtomicUsize::new(0),
            bytes_sent: AtomicU64::new(0),
            bytes_received: AtomicU64::new(params.ctrl_unread.len() as u64),
            active_inbound_lanes: AtomicUsize::new(0),
            bulk_transfers_received: AtomicU64::new(0),
            fatal_transport_closed: AtomicBool::new(false),
            fatal_close_reason: Mutex::new(None),
            fatal_write_error: Mutex::new(None),
        });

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
            bulk_encoder,
            ctrl_tx,
            inbound_rx,
            inbound_tx_weak: inbound_tx,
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
            last_write_at: now,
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
                reason: "connection shares a listener or QuicClientEndpoint UDP socket; call QuicClientEndpoint::rebind instead",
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
    #[must_use]
    pub fn is_session_resumed(&self) -> bool {
        self.session_resumed
    }

    /// Whether the initiator sent `send_name` in `0-RTT` early data.
    #[must_use]
    pub fn used_0rtt_handshake(&self) -> bool {
        self.used_0rtt_handshake
    }

    /// Aggregate `AtomCache` hit/miss statistics summed across all active
    /// outbound causal lanes.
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
    #[must_use]
    pub fn stats(&self) -> QuicDistStats {
        let active_outbound_lanes = self.outbound_lanes.iter().filter(|s| s.is_some()).count();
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
        self.last_write_at = Instant::now();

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

    /// Poll for inbound [`DistEvent`]s up to `timeout` (returning `Ok(vec![])`
    /// if `timeout` elapses with the connection still healthy).
    ///
    /// Cancellation-safe: per-lane and control stream readers run in dedicated
    /// tasks and preserve partial frame state across cancelled futures.
    ///
    /// The caller deadline starts at entry and bounds the synchronous ingest
    /// drains as well as the wait phase: a drain stops at the deadline even
    /// with ingress still queued (the remainder is delivered by the next
    /// poll). Once the terminal [`DistEvent::Closed`] has been queued, further
    /// ingress is closed and drained so the close stays the final event.
    pub async fn poll_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<DistEvent>, QuicDistError> {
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
            if now >= self.not_responding_at {
                self.push_lifecycle(DistConnectionEvent::PeerNotResponding);
                self.emit_closed_once(NodeDownReason::NetTickTimeout);
                self.quinn_conn.close(
                    quinn::VarInt::from_u32(APP_ERR_NORMAL_CLOSE),
                    b"net_tick_timeout",
                );
                return Ok(self.event_queue.drain(..).collect());
            }
            if now.saturating_duration_since(self.last_write_at) >= self.tick_interval {
                if self.ctrl_tx.send(ControlWriteCmd::Tick).is_err() {
                    let reason = NodeDownReason::SendNetTickFailed {
                        source: Arc::new(QuicDistError::Closed),
                    };
                    self.emit_closed_once(reason);
                    return Ok(self.event_queue.drain(..).collect());
                }
                self.last_write_at = now;
                self.ticks_sent += 1;
                self.push_lifecycle(DistConnectionEvent::TickSent);
            }
            if now >= caller_deadline {
                return Ok(self.event_queue.drain(..).collect());
            }

            let next_tick_at = saturating_deadline(self.last_write_at, self.tick_interval);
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
            self.event_queue.push_back(DistEvent::Closed { reason });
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
            InboundSignal::Event { evt, wire_bytes } => {
                let _ = wire_bytes;
                self.last_read_at = now;
                self.not_responding_at = saturating_deadline(now, self.net_ticktime);
                self.last_event_at = Some(now);
                match &evt {
                    DistEvent::Tick => {
                        self.ticks_received += 1;
                        self.push_lifecycle(DistConnectionEvent::TickReceived);
                        self.event_queue.push_back(evt);
                    }
                    DistEvent::Message(_) => {
                        self.messages_received += 1;
                        self.event_queue.push_back(evt);
                    }
                    DistEvent::BadFrame { .. } => {
                        self.event_queue.push_back(evt);
                        self.emit_closed_once(NodeDownReason::ConnectionClosed);
                    }
                    DistEvent::Closed { reason } => {
                        self.emit_closed_once(reason.clone());
                    }
                    DistEvent::FragmentFrame { .. } => {
                        self.event_queue.push_back(evt);
                    }
                }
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
                self.emit_closed_once(NodeDownReason::ConnectionClosed);
            }
            InboundSignal::TransportClosed { reason, fatal_err } => {
                self.metrics
                    .record_transport_closed(reason.clone(), fatal_err);
                self.emit_closed_once(reason);
            }
        }
    }

    fn maybe_update_backpressure_events(&mut self) {
        let pending = self.pending_write_bytes();
        let warn_bytes =
            (self.max_pending_writes_bytes / 100) * usize::from(self.backpressure_warn_pct);
        let recover_bytes =
            (self.max_pending_writes_bytes / 100) * usize::from(self.backpressure_recover_pct);
        if !self.backpressure_warned && pending >= warn_bytes && warn_bytes > 0 {
            self.backpressure_warned = true;
            self.push_lifecycle(DistConnectionEvent::BackpressureWarning {
                pending_bytes: pending,
                threshold: warn_bytes,
            });
        } else if self.backpressure_warned && pending <= recover_bytes {
            self.backpressure_warned = false;
            self.push_lifecycle(DistConnectionEvent::BackpressureRecovered);
        }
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
                lane as u8,
                rx,
                Arc::clone(&self.metrics),
                self.inbound_tx_weak.clone(),
            );
            self.task_registry.register(handle.abort_handle());
            self.outbound_lanes[lane] = Some(OutboundLaneSlot { encoder, tx });
        }
        self.outbound_lanes[lane]
            .as_mut()
            .expect("lane initialized")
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
            self.metrics
                .pending_write_bytes
                .fetch_add(total_added, Ordering::AcqRel);

            let (done_tx, done_rx) = if await_write {
                let (tx, rx) = oneshot::channel();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

            let (bulk_done_tx, bulk_done_rx) = oneshot::channel();
            let (ticket_done_tx, ticket_done_rx) = oneshot::channel();

            let bulk_handle = spawn_ephemeral_bulk_writer_task(
                self.quinn_conn.clone(),
                lane as u8,
                token,
                bulk_bytes,
                Arc::clone(&self.metrics),
                self.inbound_tx_weak.clone(),
                bulk_done_tx,
            );
            self.task_registry.register(bulk_handle.abort_handle());

            let slot = self.ensure_outbound_lane(lane);
            if slot
                .tx
                .send(LaneWriteCmd::Frame {
                    bytes: ticket_frame,
                    done: Some(ticket_done_tx),
                })
                .is_err()
            {
                self.metrics
                    .pending_write_bytes
                    .fetch_sub(BULK_TICKET_FRAME_LEN, Ordering::AcqRel);
                return Err(QuicDistError::Closed);
            }

            if let Some(caller_done) = done_tx {
                ::tokio::spawn(async move {
                    let r1 = bulk_done_rx.await.unwrap_or(Err(QuicDistError::Closed));
                    let r2 = ticket_done_rx.await.unwrap_or(Err(QuicDistError::Closed));
                    let _ = caller_done.send(r1.and(r2));
                });
            }

            self.messages_sent += 1;
            self.bulk_transfers_sent += 1;
            self.last_write_at = Instant::now();
            self.maybe_update_backpressure_events();
            Ok(done_rx)
        } else {
            let (bytes, lane_tx) = {
                let slot = self.ensure_outbound_lane(lane);
                (slot.encoder.send(msg)?, slot.tx.clone())
            };
            let byte_len = bytes.len();
            self.metrics
                .pending_write_bytes
                .fetch_add(byte_len, Ordering::AcqRel);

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
                self.metrics
                    .pending_write_bytes
                    .fetch_sub(byte_len, Ordering::AcqRel);
                return Err(QuicDistError::Closed);
            }

            self.messages_sent += 1;
            self.last_write_at = Instant::now();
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

        // Check watermark BEFORE mutating any lane AtomCache so a refused
        // message can be handed back intact without desynchronizing the cache.
        let pending = self.pending_write_bytes();
        if pending >= self.max_pending_writes_bytes {
            return Err(EnqueueError::BufferFull {
                msg: Box::new(msg),
                pending_bytes: pending,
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
                            wire_bytes: 4,
                        })
                        .await;
                    continue;
                }
                if len > 1024 {
                    quinn_conn.close(
                        quinn::VarInt::from_u32(APP_ERR_PROTOCOL),
                        b"oversized control stream frame",
                    );
                    notify_transport_closed(
                        &metrics,
                        &inbound_tx,
                        NodeDownReason::ConnectionClosed,
                        Some(QuicDistError::ProtocolViolation {
                            reason: format!("oversized Stream 0 frame ({len} B)"),
                        }),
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
                    quinn_conn.close(
                        quinn::VarInt::from_u32(APP_ERR_PROTOCOL),
                        b"unknown control stream frame",
                    );
                    notify_transport_closed(
                        &metrics,
                        &inbound_tx,
                        NodeDownReason::ConnectionClosed,
                        Some(QuicDistError::ProtocolViolation {
                            reason: "unrecognized frame on Stream Class 0".to_owned(),
                        }),
                    );
                    return;
                }
            }
            if consumed > 0 {
                buf.drain(..consumed);
            }
            match recv.read(&mut scratch).await {
                Ok(Some(n)) => {
                    metrics.bytes_received.fetch_add(n as u64, Ordering::AcqRel);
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
    lane_idx: u8,
    mut rx: mpsc::UnboundedReceiver<LaneWriteCmd>,
    metrics: Arc<SharedMetrics>,
    inbound_tx: mpsc::Sender<InboundSignal>,
) -> JoinHandle<()> {
    ::tokio::spawn(async move {
        let mut stream: Option<quinn::SendStream> = None;
        while let Some(cmd) = rx.recv().await {
            match cmd {
                LaneWriteCmd::Frame { bytes, done } => {
                    let len = bytes.len();
                    if stream.is_none() {
                        match quinn_conn.open_uni().await {
                            Ok(mut s) => {
                                if let Err(e) = s.write_all(&[STREAM_CLASS_CAUSAL, lane_idx]).await
                                {
                                    metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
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
                                metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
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
                            metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
                            metrics
                                .flushed_since_last_check
                                .fetch_add(len, Ordering::AcqRel);
                            metrics.bytes_sent.fetch_add(len as u64, Ordering::AcqRel);
                            if let Some(d) = done {
                                let _ = d.send(Ok(()));
                            }
                        }
                        Err(e) => {
                            metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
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
    ::tokio::spawn(async move {
        let len = bulk_bytes.len();
        let mut s = match quinn_conn.open_uni().await {
            Ok(s) => s,
            Err(e) => {
                metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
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
            metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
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
                metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
                metrics
                    .flushed_since_last_check
                    .fetch_add(len, Ordering::AcqRel);
                metrics.bytes_sent.fetch_add(len as u64, Ordering::AcqRel);
                let _ = done.send(Ok(()));
            }
            Err(e) => {
                metrics.pending_write_bytes.fetch_sub(len, Ordering::AcqRel);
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
        let mut seen_lanes = vec![false; max_lanes];
        loop {
            let mut uni = match quinn_conn.accept_uni().await {
                Ok(s) => s,
                Err(_) => {
                    rendezvous.close_all();
                    return;
                }
            };

            let mut hdr = [0u8; 2];
            if let Err(e) = uni.read_exact(&mut hdr).await {
                if quinn_conn.close_reason().is_some() {
                    rendezvous.close_all();
                    return;
                }
                fail_bulk_or_uni_stream(
                    &quinn_conn,
                    &rendezvous,
                    &metrics,
                    &inbound_tx,
                    b"truncated unidirectional stream header",
                    QuicDistError::ReadExact(e),
                );
                return;
            }
            metrics.bytes_received.fetch_add(2, Ordering::AcqRel);
            let class = hdr[0];
            let lane_idx = hdr[1] as usize;

            match class {
                STREAM_CLASS_CAUSAL => {
                    if lane_idx >= max_lanes || seen_lanes[lane_idx] {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            b"invalid or duplicate causal lane stream",
                            QuicDistError::ProtocolViolation {
                                reason: format!(
                                    "invalid or duplicate Stream Class 1 lane index {lane_idx}"
                                ),
                            },
                        );
                        return;
                    }
                    seen_lanes[lane_idx] = true;
                    metrics.active_inbound_lanes.fetch_add(1, Ordering::AcqRel);

                    let decoder =
                        Connection::establish(negotiated_flags, local_creation, peer_creation);
                    let rv = Arc::clone(&rendezvous);
                    let m = Arc::clone(&metrics);
                    let tx = inbound_tx.clone();
                    let qc = quinn_conn.clone();
                    let child = ::tokio::spawn(async move {
                        run_inbound_causal_lane(qc, uni, decoder, rv, m, tx).await;
                    });
                    task_registry.register(child.abort_handle());
                }
                STREAM_CLASS_BULK => {
                    if lane_idx >= max_lanes {
                        fail_bulk_or_uni_stream(
                            &quinn_conn,
                            &rendezvous,
                            &metrics,
                            &inbound_tx,
                            b"invalid bulk lane index",
                            QuicDistError::ProtocolViolation {
                                reason: format!(
                                    "invalid Stream Class 2 bulk lane index {lane_idx}"
                                ),
                            },
                        );
                        return;
                    }
                    let rv = Arc::clone(&rendezvous);
                    let m = Arc::clone(&metrics);
                    let tx = inbound_tx.clone();
                    let qc = quinn_conn.clone();
                    let child = ::tokio::spawn(async move {
                        run_inbound_bulk_stream(
                            qc,
                            uni,
                            bulk_flags,
                            local_creation,
                            peer_creation,
                            rv,
                            m,
                            tx,
                        )
                        .await;
                    });
                    task_registry.register(child.abort_handle());
                }
                other => {
                    fail_bulk_or_uni_stream(
                        &quinn_conn,
                        &rendezvous,
                        &metrics,
                        &inbound_tx,
                        b"unknown unidirectional stream class",
                        QuicDistError::ProtocolViolation {
                            reason: format!(
                                "unknown QUIC unidirectional stream class 0x{other:02x}"
                            ),
                        },
                    );
                    return;
                }
            }
        }
    })
}

fn fail_bulk_or_uni_stream(
    quinn_conn: &quinn::Connection,
    rendezvous: &BulkRendezvous,
    metrics: &SharedMetrics,
    inbound_tx: &mpsc::Sender<InboundSignal>,
    close_reason: &[u8],
    fatal_err: QuicDistError,
) {
    rendezvous.close_all();
    quinn_conn.close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), close_reason);
    notify_transport_closed(
        metrics,
        inbound_tx,
        NodeDownReason::ConnectionClosed,
        Some(fatal_err),
    );
}

async fn run_inbound_causal_lane(
    quinn_conn: quinn::Connection,
    mut recv: quinn::RecvStream,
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
                        wire_bytes: 4,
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
                // Pause ONLY this causal lane until its paired ephemeral bulk
                // stream completes, preserving 100% strict per-pair FIFO while
                // all other 63 causal lanes run unblocked!
                match rendezvous.take_or_wait(token).await {
                    Some(Ok((evt, wire_bytes))) => {
                        let _ = inbound_tx
                            .send(InboundSignal::Event { evt, wire_bytes })
                            .await;
                    }
                    Some(Err(err)) => {
                        let _ = inbound_tx
                            .send(InboundSignal::Event {
                                evt: DistEvent::BadFrame { source: err },
                                wire_bytes: 0,
                            })
                            .await;
                        quinn_conn
                            .close(quinn::VarInt::from_u32(APP_ERR_PROTOCOL), b"bad bulk frame");
                        return;
                    }
                    None => return,
                }
                continue;
            }

            let events = decoder.feed_bytes(frame);
            consumed += 4 + len;
            for evt in events {
                let is_bad = matches!(evt, DistEvent::BadFrame { .. });
                let _ = inbound_tx
                    .send(InboundSignal::Event {
                        evt,
                        wire_bytes: 4 + len,
                    })
                    .await;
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
                metrics.bytes_received.fetch_add(n as u64, Ordering::AcqRel);
                buf.extend_from_slice(&scratch[..n]);
            }
            Ok(None) => return,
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
    metrics
        .bytes_received
        .fetch_add(header.len() as u64, Ordering::AcqRel);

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
                wire_bytes: 20,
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
    if let Err(reason) = lease.try_grow(4) {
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
                if let Err(reason) = lease.try_grow(n) {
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
                metrics.bytes_received.fetch_add(n as u64, Ordering::AcqRel);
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

    let mut decoder = Connection::establish(bulk_flags, local_creation, peer_creation);
    let mut events = decoder.feed_bytes(&frame);
    let outcome = match events.pop() {
        Some(DistEvent::BadFrame { source }) => Err(source),
        Some(evt) => {
            metrics
                .bulk_transfers_received
                .fetch_add(1, Ordering::AcqRel);
            Ok((evt, frame.len()))
        }
        None => Err(DistError::BadFraming {
            reason: "ephemeral bulk stream carried incomplete distribution frame",
        }),
    };

    if let Err(reason) = rendezvous.complete(token, outcome, lease) {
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
        let metrics = SharedMetrics {
            pending_write_bytes: AtomicUsize::new(0),
            flushed_since_last_check: AtomicUsize::new(0),
            bytes_sent: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            active_inbound_lanes: AtomicUsize::new(0),
            bulk_transfers_received: AtomicU64::new(0),
            fatal_transport_closed: AtomicBool::new(false),
            fatal_close_reason: Mutex::new(None),
            fatal_write_error: Mutex::new(None),
        };
        let (tx, _rx) = mpsc::channel(1);
        tx.try_send(InboundSignal::Event {
            evt: DistEvent::Tick,
            wire_bytes: 4,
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
        await_close_barriers(&mut lanes, &ctrl_tx, Duration::from_millis(250)).await;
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
        let started = Instant::now();
        await_close_barriers(&mut stalled_lanes, &ctrl_tx2, Duration::from_millis(30)).await;
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "stalled lane must remain bounded by close timeout"
        );
        let _ = ctrl_task2.await;
    }
}
