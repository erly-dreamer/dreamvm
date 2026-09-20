//! Plain and TLS transports for one distribution peer.
//!
//! [`PeerConnection`](crate::PeerConnection) wraps one of two erly distribution
//! connections behind the [`DistTransport`] enum:
//!
//! - [`DistTransport::Plain`] wraps `erly_erldist_tokio::DistConnection`.
//! - [`DistTransport::Tls`] wraps
//!   `erly_erldist_tls_tokio::TlsDistConnection`, the equivalent of selecting
//!   OTP's `inet_tls` distribution transport.
//!
//! Both run the *identical* dist handshake + ETF codec from `erly-erldist`;
//! they differ only in whether the bytes ride a raw `TcpStream` or a
//! `tokio-rustls` stream. Wrapping them in one enum means the router, the
//! per-connection link/monitor tables, and the node coordinator's pool drive a
//! TLS peer and a plaintext peer through exactly the same code path: the only
//! difference is which arm a `connect`/`accept` produced. Both adapters
//! implement `erly_erldist::AsyncAdapter`, but DREAM's drive surface also needs
//! the inherent `peer()` / `close()` / (plaintext-only) `poll_with_timeout`
//! methods, which live outside that trait, so the enum delegates explicitly
//! rather than boxing a `dyn AsyncAdapter`.
//!
//! # `poll_with_timeout` and the TLS transport
//!
//! The plaintext `DistConnection` exposes `poll_with_timeout(read_window)` so
//! the node's concurrent drive loop can gather a quiet peer with a short read
//! window. `TlsDistConnection` exposes only the `AsyncAdapter::poll`, whose
//! inbound read blocks up to one tick interval (~15s) on a quiet peer. Leaving
//! that unbounded made every `poll_all` over a quiet TLS link block a full
//! tick, so a TLS mesh's post-handshake convergence (settle polls, broadcast
//! delivery, and nodedown detection) can stall for a full tick.
//! [`DistTransport::poll_with_timeout`]
//! now bounds the TLS arm by racing the full-tick `poll` against the caller's
//! `read_timeout` (cancel-safe; see the method docs), so a quiet TLS peer
//! yields promptly with no events while the net-tick still fires on every
//! call. Threading a native `poll_with_timeout` onto the TLS adapter remains a
//! possible erly improvement; the DREAM-side bound preserves the required
//! behavior today.
//!
//! # The OTP model
//!
//! OTP selects the distribution transport module by `-proto_dist` (`inet_tcp`
//! vs `inet_tls`); both drive the same handshake + frame path over their
//! respective sockets. [`DistTransport`] is the Rust analogue of that
//! per-connection transport selection.

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "term-heap-kernel-migration")]
use erly_erldist::{
    PreparedDistFrame, PreparedDistSend, PreparedDistSendFailure, PreparedDistSpawnReply,
    PreparedDistSpawnReplyFailure, PreparedDistSpawnRequest, PreparedDistSpawnRequestFailure,
    PreparedFrameCommitFailure,
};
use erly_erldist_tls_tokio::{TlsDistConnection, TlsDistListener, TlsDistListenerNoEpmd};
use erly_erldist_tokio::{
    AsyncAdapter, DFlags, DistConnection, DistEvent, DistListener, DistListenerNoEpmd, DistMessage,
    TrafficObserver,
};

use crate::dist_out_queue::DistOutQueueShared;
use crate::error::DistError;

/// A live distribution transport to one peer: plaintext or TLS.
///
/// Both connection types are large (a plaintext `DistConnection` is ~460 bytes;
/// `TlsDistConnection` carries the rustls state on top), so both variants are
/// boxed. Each variant also retains the VM accounting `Arc`, so transports can
/// reinstall observers without consulting ambient runtime context.
pub enum DistTransport {
    /// Plaintext TCP distribution.
    Plain(
        Box<DistConnection>,
        Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ),
    /// TLS-wrapped distribution.
    Tls(
        Box<TlsDistConnection>,
        Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ),
}

impl DistTransport {
    /// This node's name as established by the distribution handshake.
    ///
    /// For an ordinary named node this is the configured local identity. For a
    /// dynamic initiator (`DFLAG_NAME_ME`) it is the name assigned by the peer.
    pub(crate) fn local_node_name(&self) -> &erly_symbols::NodeName {
        match self {
            DistTransport::Plain(c, _) => c.local_node_name(),
            DistTransport::Tls(c, _) => c.local_node_name(),
        }
    }

    /// This node's creation as established by the distribution handshake.
    ///
    /// Dynamic initiators receive their creation from the naming peer, so the
    /// connection is the authority rather than the pre-handshake identity.
    pub(crate) fn local_creation(&self) -> u32 {
        match self {
            DistTransport::Plain(c, _) => c.local_creation(),
            DistTransport::Tls(c, _) => c.local_creation(),
        }
    }

    /// Encode a frame and BLOCK until every byte reaches the socket.
    ///
    /// No production path uses this. A connection is shared node state: the node
    /// coordinator drives every peer's outbound flush on the same task that
    /// drives the scheduler, so awaiting a full socket here stops every BEAM
    /// process on the node rather than the one that sent. Outbound frames go
    /// through [`Self::enqueue`] plus [`Self::try_flush`] instead
    /// (`PeerConnection::dispatch_with_backpressure` for messages,
    /// `dispatch_control` for control signals), which is also what OTP does:
    /// `erts_dsig_send` queues on the connection's output queue and never writes
    /// the socket synchronously.
    ///
    /// Retained for tests that need a write to fail against a dead socket, and
    /// `#[cfg(test)]` so that stays true. `PeerConnection::conn` is private and
    /// nothing else in the workspace holds a `DistTransport`, so the only place
    /// this can be called from is this crate's own unit tests -- which makes the
    /// compiler the guard here, rather than a source scan that has to be
    /// remembered. Reintroducing a blocking write on a production path is then a
    /// build error naming this method, not a review catch.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying transport write fails (broken pipe,
    /// connection reset, TLS write error).
    #[cfg(test)]
    pub async fn send(&mut self, msg: DistMessage) -> Result<(), DistError> {
        match self {
            DistTransport::Plain(c, _) => c.send(msg).await.map_err(DistError::from),
            DistTransport::Tls(c, _) => c.send(msg).await.map_err(DistError::from),
        }
    }

    /// ENCODE + QUEUE an outbound frame WITHOUT flushing (the accumulating
    /// producer seam). Both transports participate: the plaintext arm queues into
    /// erly's write buffer; the TLS arm queues into the rustls-backed write buffer
    /// (drained by the non-blocking `try_flush` that drives rustls' encrypt path
    /// with WouldBlock tolerated, the TLS counterpart of the plaintext
    /// non-blocking flush).
    ///
    /// # Errors
    ///
    /// Returns `Err` if encoding the message to wire bytes fails.
    pub fn enqueue(&mut self, msg: DistMessage) -> Result<(), DistError> {
        match self {
            DistTransport::Plain(c, _) => c.enqueue(msg).map_err(DistError::from),
            DistTransport::Tls(c, _) => c.enqueue(msg).map_err(DistError::from),
        }
    }

    /// Frame one segmented ETF send through this exact negotiated connection.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure> {
        match self {
            DistTransport::Plain(c, _) => c.prepare_preencoded_send(send),
            DistTransport::Tls(c, _) => c.prepare_preencoded_send(send),
        }
    }

    /// Frame one spawn request with segmented options and arguments through
    /// this exact negotiated connection.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure> {
        match self {
            DistTransport::Plain(c, _) => c.prepare_preencoded_spawn_request(request),
            DistTransport::Tls(c, _) => c.prepare_preencoded_spawn_request(request),
        }
    }

    /// Frame one control-only spawn reply through this exact negotiated
    /// connection.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_preencoded_spawn_reply(
        &self,
        reply: PreparedDistSpawnReply,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnReplyFailure> {
        match self {
            DistTransport::Plain(c, _) => c.prepare_preencoded_spawn_reply(reply),
            DistTransport::Tls(c, _) => c.prepare_preencoded_spawn_reply(reply),
        }
    }

    /// Compute the exact combined ETF token and payload allowance for one
    /// prepared send on this live adapter.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepared_send_term_budget(
        &self,
        from: &erly_symbols::Pid,
        target: &erly_erldist::PreparedDistSendTarget,
        traced: bool,
    ) -> Result<usize, erly_erldist::PreparedDistSendFailureKind> {
        match self {
            DistTransport::Plain(c, _) => c.prepared_send_term_budget(from, target, traced),
            DistTransport::Tls(c, _) => c.prepared_send_term_budget(from, target, traced),
        }
    }

    /// Compute the exact combined options and arguments allowance for one
    /// prepared spawn request on this live adapter.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn prepared_spawn_request_term_budget(
        &self,
        request_id: &erly_symbols::Ref,
        from: &erly_symbols::Pid,
        group_leader: &erly_symbols::Pid,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Result<usize, erly_erldist::PreparedDistSpawnRequestFailureKind> {
        match self {
            DistTransport::Plain(c, _) => c.prepared_spawn_request_term_budget(
                request_id,
                from,
                group_leader,
                module,
                function,
                arity,
            ),
            DistTransport::Tls(c, _) => c.prepared_spawn_request_term_budget(
                request_id,
                from,
                group_leader,
                module,
                function,
                arity,
            ),
        }
    }

    /// Admit, publish, and install one exact prepared FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn enqueue_prepared_with<PublicationError>(
        &mut self,
        frame: PreparedDistFrame,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), PreparedFrameCommitFailure<PublicationError>> {
        match self {
            DistTransport::Plain(c, _) => c.enqueue_prepared_with(frame, publish),
            DistTransport::Tls(c, _) => c.enqueue_prepared_with(frame, publish),
        }
    }

    /// NON-BLOCKING partial flush of the queued write buffer: push as many bytes
    /// as the socket accepts right now, returning the number flushed (`0` if not
    /// writable). Both transports; the TLS arm drives rustls' encrypt-then-write
    /// pipeline with a no-op waker and leaves the residual queued on WouldBlock.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying transport write fails.
    pub fn try_flush(&mut self) -> Result<usize, DistError> {
        match self {
            DistTransport::Plain(c, _) => c.try_flush().map_err(DistError::from),
            DistTransport::Tls(c, _) => c.try_flush().map_err(DistError::from),
        }
    }

    /// Bytes currently queued in the transport's write buffer (the accumulating
    /// producer's live back-pressure signal). For TLS this counts plaintext
    /// still awaiting rustls, not TLS records rustls has already buffered
    /// internally: the non-blocking flush feeds rustls only while its send
    /// buffer has drained, so a stalled peer's backlog stays visible here
    /// (what `+zdbbl` needs).
    pub fn pending_write_bytes(&self) -> usize {
        match self {
            DistTransport::Plain(c, _) => c.pending_write_bytes(),
            DistTransport::Tls(c, _) => c.pending_write_bytes(),
        }
    }

    /// Whether one admitted segmented frame still owns the adapter FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_pending_prepared_write(&self) -> bool {
        match self {
            DistTransport::Plain(c, _) => c.has_pending_prepared_write(),
            DistTransport::Tls(c, _) => c.has_pending_prepared_write(),
        }
    }

    /// Current dead-peer timeout on this live transport.
    pub fn net_ticktime(&self) -> Duration {
        match self {
            DistTransport::Plain(c, _) => c.net_ticktime(),
            DistTransport::Tls(c, _) => c.net_ticktime(),
        }
    }

    /// Current periodic tick cadence on this live transport.
    pub fn tick_interval(&self) -> Duration {
        match self {
            DistTransport::Plain(c, _) => c.tick_interval(),
            DistTransport::Tls(c, _) => c.tick_interval(),
        }
    }

    /// Change the net tick time on this live transport.
    ///
    /// # Errors
    ///
    /// Returns a typed plaintext or TLS error when the derived cadence is
    /// invalid.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), DistError> {
        match self {
            DistTransport::Plain(c, _) => c.set_net_ticktime(net_ticktime).map_err(DistError::from),
            DistTransport::Tls(c, _) => c.set_net_ticktime(net_ticktime).map_err(DistError::from),
        }
    }

    /// Queue one OTP ticktime-transition auxiliary tick without socket I/O.
    ///
    /// The transport applies OTP's visibility rule: a visible peer with
    /// pending output is skipped, while an idle visible peer and every hidden
    /// peer receive the tick. The ordinary non-blocking serve-loop flush drives
    /// the queued frame later, so a backpressured peer cannot stall its owner.
    /// Returns `true` when a tick was queued and `false` when it was skipped.
    ///
    /// # Errors
    ///
    /// Returns a typed plaintext or TLS error when the connection is closed.
    pub fn enqueue_aux_tick(&mut self) -> Result<bool, DistError> {
        match self {
            DistTransport::Plain(c, _) => c.enqueue_aux_tick().map_err(DistError::from),
            DistTransport::Tls(c, _) => c.enqueue_aux_tick().map_err(DistError::from),
        }
    }

    /// Poll for the next batch of decoded events, blocking up to one tick
    /// interval on a quiet peer (the single-peer drive path).
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying transport read fails (peer reset, TLS
    /// read error, ETF decode error).
    pub async fn poll(&mut self) -> Result<Vec<DistEvent>, DistError> {
        match self {
            DistTransport::Plain(c, _) => c.poll().await.map_err(DistError::from),
            DistTransport::Tls(c, _) => c.poll().await.map_err(DistError::from),
        }
    }

    /// Poll for events with a bounded inbound-read window.
    ///
    /// The plaintext transport honours `read_timeout` natively (erly's
    /// `poll_with_timeout`). The TLS transport exposes only the full-tick
    /// `AsyncAdapter::poll`, whose inbound read blocks up to one tick interval
    /// (~15s) on a quiet peer; left unbounded that stalls the concurrent
    /// multi-peer driver for a full tick on every idle TLS link. We bound it
    /// here by racing the full-tick `poll` against a `read_timeout` deadline:
    /// when the deadline wins, the in-flight `poll` future is dropped and we
    /// return "no events this slice", the same empty-on-timeout contract as
    /// the plaintext arm.
    ///
    /// This is cancel-safe. erly's TLS `poll` does its tick-send and dead-peer
    /// (net-tick-timeout) checks BEFORE it blocks on the socket read, so those
    /// run on every call regardless of when we cancel; the cancellation only
    /// ever interrupts a pending `read_buf`, which consumes no bytes until it
    /// completes, so dropping it loses nothing and the next call re-reads. The
    /// net-tick therefore still fires every call (preserving the idle-cluster
    /// keepalive invariant), and a quiet TLS peer now yields promptly instead
    /// of pinning the driver for a tick interval.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying transport read fails. A timeout returns
    /// `Ok(vec![])`, not `Err`.
    pub async fn poll_with_timeout(
        &mut self,
        read_timeout: Duration,
    ) -> Result<Vec<DistEvent>, DistError> {
        match self {
            DistTransport::Plain(c, _) => c
                .poll_with_timeout(read_timeout)
                .await
                .map_err(DistError::from),
            DistTransport::Tls(c, _) => match tokio::time::timeout(read_timeout, c.poll()).await {
                Ok(res) => res.map_err(DistError::from),
                // Deadline won: the pending read is cancelled (cancel-safe, no
                // bytes consumed); report no events for this slice.
                Err(_elapsed) => Ok(Vec::new()),
            },
        }
    }

    /// The capability flags negotiated at handshake time.
    pub fn negotiated_flags(&self) -> DFlags {
        match self {
            DistTransport::Plain(c, _) => c.negotiated_flags(),
            DistTransport::Tls(c, _) => c.negotiated_flags(),
        }
    }

    /// The peer's creation number (from its `PeerInfo`).
    pub fn peer_creation(&self) -> u32 {
        match self {
            DistTransport::Plain(c, _) => c.peer().creation,
            DistTransport::Tls(c, _) => c.peer().creation,
        }
    }

    /// The peer's node identity.
    pub fn peer_name(&self) -> erly_symbols::NodeName {
        match self {
            DistTransport::Plain(c, _) => c.peer().name.clone(),
            DistTransport::Tls(c, _) => c.peer().name.clone(),
        }
    }

    /// Whether this transport is TLS-protected (diagnostics / tests).
    pub fn is_tls(&self) -> bool {
        matches!(self, DistTransport::Tls(_, _))
    }

    /// Gracefully close the connection (consumes the transport).
    ///
    /// # Errors
    ///
    /// Returns `Err` if the underlying close flush fails.
    pub async fn close(self) -> Result<(), DistError> {
        match self {
            DistTransport::Plain(c, _) => c.close().await.map_err(DistError::from),
            DistTransport::Tls(c, _) => c.close().await.map_err(DistError::from),
        }
    }
}

/// Feeds every distribution wire frame into the node-wide `statistics(io)`
/// aggregate (`dreamvm_resources::io_accounting`).
///
/// In C BEAM a distribution connection is an `inet_drv` socket (plain
/// `inet_tcp` or TLS-wrapped `inet_tls`), so every byte the dist controller
/// reads or writes flows through the port I/O layer and counts toward
/// `statistics(io)`. A live OTP 29 oracle confirms it: routing a message
/// carrying a 1000-byte binary to a peer advances the `{output, _}` total by
/// ~1273, the ETF-encoded term plus the distribution-header framing and the
/// 4-byte length prefix, i.e. the full wire frame, not the raw payload.
///
/// DREAM's dist wire I/O lives inside erly (`erly-erldist-tokio` /
/// `erly-erldist-tls-tokio`), not inet's `SocketInner`, so those bytes would be
/// invisible to `statistics(io)` without this hook. erly's [`TrafficObserver`]
/// delivers the complete length-prefixed frame for every decoded/encoded frame,
/// in wire order, exactly what `inet_drv` counts. Installed on every
/// connection (plaintext and TLS, initiator and acceptor) as it becomes a
/// [`DistTransport`].
///
/// The observer only sees post-handshake frames (the handshake bytes are
/// written directly by erly before a `Connection` exists), so DREAM's absolute
/// total omits the small fixed handshake overhead. That is consistent with the
/// counter's VM-internal contract: the absolute is not byte-matchable to C
/// BEAM, only the per-message accounting *behaviour* is (a message moving the
/// totals by its full wire size), and the handshake is a one-time cost that
/// predates any delta a consumer measures.
///
struct StatIoObserver {
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    out_queue: Option<Arc<DistOutQueueShared>>,
}

impl StatIoObserver {
    /// Accounting-only observer (no output-queue back-pressure).
    fn accounting_only(io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>) -> Self {
        Self {
            io_accounting,
            out_queue: None,
        }
    }

    fn with_out_queue(
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
        out_queue: Arc<DistOutQueueShared>,
    ) -> Self {
        Self {
            io_accounting,
            out_queue: Some(out_queue),
        }
    }
}

impl TrafficObserver for StatIoObserver {
    fn on_inbound(&self, bytes: &[u8], _event: &DistEvent) {
        self.io_accounting.record_input(bytes.len());
    }

    fn on_outbound(&self, bytes: &[u8], _message: &DistMessage) {
        self.io_accounting.record_output(bytes.len());
        if let Some(out_queue) = self.out_queue.as_ref() {
            out_queue.observe_outbound(bytes.len() as u64);
        }
    }

    fn on_outbound_prepared(&self, frame: &erly_erldist::PreparedDistFrame) {
        self.io_accounting.record_output(frame.remaining_len());
        // Prepared send admission drives the output watermark explicitly via
        // `note_frame_queued`. Feeding the observer into `out_queue` here would
        // count the same frame twice and could erase a real busy crossing.
    }

    fn on_outbound_tick(&self, bytes: &[u8]) {
        self.io_accounting.record_output(bytes.len());
    }
}

impl DistTransport {
    pub(crate) fn plain(
        mut connection: DistConnection,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        connection.set_traffic_observer(Arc::new(StatIoObserver::accounting_only(Arc::clone(
            &io_accounting,
        ))));
        Self::Plain(Box::new(connection), io_accounting)
    }

    pub(crate) fn tls(
        mut connection: TlsDistConnection,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        connection.set_traffic_observer(Arc::new(StatIoObserver::accounting_only(Arc::clone(
            &io_accounting,
        ))));
        Self::Tls(Box::new(connection), io_accounting)
    }

    /// Attach a connection's output-queue watermark observer while preserving
    /// this transport's VM accounting handle.
    pub fn attach_out_queue(&mut self, out_queue: Arc<DistOutQueueShared>) {
        match self {
            DistTransport::Plain(connection, io_accounting) => {
                connection.set_traffic_observer(Arc::new(StatIoObserver::with_out_queue(
                    Arc::clone(io_accounting),
                    out_queue,
                )))
            }
            DistTransport::Tls(connection, io_accounting) => {
                connection.set_traffic_observer(Arc::new(StatIoObserver::with_out_queue(
                    Arc::clone(io_accounting),
                    out_queue,
                )))
            }
        }
    }
}

impl From<DistConnection> for DistTransport {
    fn from(c: DistConnection) -> Self {
        Self::plain(
            c,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
    }
}

impl From<TlsDistConnection> for DistTransport {
    fn from(c: TlsDistConnection) -> Self {
        Self::tls(
            c,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
    }
}

/// A bound distribution listener: EPMD-registered (plaintext or TLS) or
/// ERL_DIST_PORT no-EPMD (plaintext or TLS).
///
/// The acceptor-side analogue of [`DistTransport`]: it wraps one of four erly
/// listener types and exposes a transport-blind accept surface the node
/// coordinator drives. Each `accept` yields a [`DistTransport`] whose arm
/// matches the listener's, so an accepted TLS peer and an accepted plaintext
/// peer both flow into the same `PeerConnection`.
///
/// The EPMD-registered variants (`Plain`/`Tls`) *hold* the EPMD registration
/// for their lifetime; dropping them deregisters the node. The no-EPMD variants
/// (`PlainNoEpmd`/`TlsNoEpmd`) hold only the bound TCP socket; EPMD is not
/// contacted at all.
///
/// The `creation` accessor returns the listener's current handshake creation.
/// EPMD-registered arms start with the value EPMD assigned, while no-EPMD arms
/// start with a fixed placeholder (`1`, correct for a single-incarnation k8s
/// container: creation distinguishes node restarts, and a fixed-port container
/// is replaced, not restarted in place). The coordinator can finalize any arm
/// before accepting through [`set_creation`](Self::set_creation), after which
/// that value reads through.
pub enum DistListenerHandle {
    /// An EPMD-registered plaintext TCP listener.
    Plain(Box<DistListener>),
    /// An EPMD-registered TLS listener.
    Tls(Box<TlsDistListener>),
    /// A plaintext TCP listener with no EPMD registration.
    PlainNoEpmd(Box<DistListenerNoEpmd>),
    /// A TLS listener with no EPMD registration.
    TlsNoEpmd(Box<TlsDistListenerNoEpmd>),
}

impl DistListenerHandle {
    /// The listen port (EPMD-registered or directly bound).
    ///
    /// For EPMD-registered listeners this is the port EPMD recorded; for no-EPMD
    /// listeners it is the actual bound port.
    pub fn epmd_registered_port(&self) -> u16 {
        match self {
            DistListenerHandle::Plain(l) => l.epmd_registered_port(),
            DistListenerHandle::Tls(l) => l.epmd_registered_port(),
            DistListenerHandle::PlainNoEpmd(l) => l.listen_port(),
            DistListenerHandle::TlsNoEpmd(l) => l.listen_port(),
        }
    }

    /// The node creation for this listener.
    ///
    /// For EPMD-registered listeners, `bind` initializes this from the
    /// `ALIVE2_X_RESP`. The node coordinator may finalize it through
    /// [`set_creation`](Self::set_creation) before accepting. Accepted
    /// connections advertise the current value; it is the creation a peer
    /// embeds in pids/ports/refs minted for this node.
    ///
    /// For no-EPMD listeners (`ERL_DIST_PORT` mode) there is no external service
    /// to assign a creation, so this reads the fixed bind-time placeholder `1`.
    /// A fixed-port container is typically replaced rather than restarted in
    /// place, so a static creation is the correct single-incarnation value.
    /// A custom `-epmd_module`'s `register_node/3` is handled differently: it
    /// DOES hand back a real creation, which the coordinator adopts via
    /// [`set_creation`](Self::set_creation); this accessor then returns that
    /// value instead of the placeholder.
    ///
    /// Mirrors OTP's `net_kernel:set_node(Node, Creation)`, which adopts the
    /// `erl_epmd:register_node/3` creation as the node's own.
    pub fn creation(&self) -> u32 {
        match self {
            DistListenerHandle::Plain(l) => l.creation(),
            DistListenerHandle::Tls(l) => l.creation(),
            // Reads through to the placeholder (1) unless a custom
            // `-epmd_module` stamped a registrar-assigned value via
            // `set_creation`.
            DistListenerHandle::PlainNoEpmd(l) => l.creation(),
            DistListenerHandle::TlsNoEpmd(l) => l.creation(),
        }
    }

    /// Finalize the creation every listener arm advertises.
    ///
    /// The `-epmd_module` listen path uses this: after `Mod:register_node/3`
    /// returns `{ok, Creation}`, the coordinator stamps it here so every
    /// subsequently accepted inbound handshake advertises the registered
    /// creation instead of `bind_without_epmd`'s bind-time placeholder,
    /// matching the initial value the EPMD-registered arms receive at `bind`
    /// time. Must be called before the first `accept`/`accept_with_timeout`:
    /// all four underlying listener types clone their current local identity
    /// into each accepted handshake, so a change after the first accept only
    /// affects later connections.
    ///
    /// EPMD-registered listeners already start with the `ALIVE2_X_RESP`
    /// creation. They remain mutable here because the node coordinator owns
    /// the final incarnation decision and may adjust that value before the
    /// listener is exposed to an accept loop.
    ///
    /// Mirrors OTP's `net_kernel:set_node(Node, Creation)`, which adopts the
    /// creation the EPMD callback (or the `-epmd_module` replacement) returned.
    pub fn set_creation(&mut self, creation: u32) {
        match self {
            DistListenerHandle::Plain(l) => l.set_creation(creation),
            DistListenerHandle::Tls(l) => l.set_creation(creation),
            DistListenerHandle::PlainNoEpmd(l) => l.set_creation(creation),
            DistListenerHandle::TlsNoEpmd(l) => l.set_creation(creation),
        }
    }

    /// Whether this listener accepts TLS connections.
    pub fn is_tls(&self) -> bool {
        matches!(
            self,
            DistListenerHandle::Tls(_) | DistListenerHandle::TlsNoEpmd(_)
        )
    }

    /// Whether this listener was bound without EPMD registration.
    pub fn is_epmd_bypassed(&self) -> bool {
        matches!(
            self,
            DistListenerHandle::PlainNoEpmd(_) | DistListenerHandle::TlsNoEpmd(_)
        )
    }

    /// Accept and fully establish the next inbound connection (TLS handshake,
    /// if applicable, then the dist acceptor handshake).
    ///
    /// # Errors
    ///
    /// Returns `Err` if the TCP/TLS accept, the TLS handshake, or the dist
    /// acceptor handshake fails. A wrong-cookie peer fails the digest check
    /// inside erly and surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`.
    pub async fn accept(&mut self) -> Result<DistTransport, DistError> {
        match self {
            DistListenerHandle::Plain(l) => Ok(l.accept().await?.into()),
            DistListenerHandle::Tls(l) => Ok(l.accept().await?.into()),
            DistListenerHandle::PlainNoEpmd(l) => Ok(l.accept().await?.into()),
            DistListenerHandle::TlsNoEpmd(l) => Ok(l.accept().await?.into()),
        }
    }

    pub(crate) async fn accept_with_io_accounting(
        &mut self,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Result<DistTransport, DistError> {
        match self {
            DistListenerHandle::Plain(l) => {
                Ok(DistTransport::plain(l.accept().await?, io_accounting))
            }
            DistListenerHandle::Tls(l) => Ok(DistTransport::tls(l.accept().await?, io_accounting)),
            DistListenerHandle::PlainNoEpmd(l) => {
                Ok(DistTransport::plain(l.accept().await?, io_accounting))
            }
            DistListenerHandle::TlsNoEpmd(l) => {
                Ok(DistTransport::tls(l.accept().await?, io_accounting))
            }
        }
    }

    /// Accept the next inbound connection, waiting at most `timeout`.
    ///
    /// `Ok(None)` if `timeout` elapses before a connection arrives.
    ///
    /// # Errors
    ///
    /// Same failure modes as [`accept`](Self::accept).
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<DistTransport>, DistError> {
        match self {
            DistListenerHandle::Plain(l) => {
                Ok(l.accept_with_timeout(timeout).await?.map(Into::into))
            }
            DistListenerHandle::Tls(l) => Ok(l.accept_with_timeout(timeout).await?.map(Into::into)),
            DistListenerHandle::PlainNoEpmd(l) => {
                Ok(l.accept_with_timeout(timeout).await?.map(Into::into))
            }
            // TlsDistListenerNoEpmd does not expose `accept_with_timeout`;
            // wrap the accept in a tokio timeout, the same pattern used in
            // `DistTransport::poll_with_timeout` for the TLS poll path.
            // The `accept` future is cancel-safe (no bytes are consumed until
            // the full accept completes) so dropping an in-progress accept on
            // timeout loses nothing.
            DistListenerHandle::TlsNoEpmd(l) => {
                match tokio::time::timeout(timeout, l.accept()).await {
                    Ok(res) => Ok(Some(res.map_err(DistError::from)?.into())),
                    Err(_elapsed) => Ok(None),
                }
            }
        }
    }

    pub(crate) async fn accept_with_timeout_and_io_accounting(
        &mut self,
        timeout: Duration,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Result<Option<DistTransport>, DistError> {
        match self {
            DistListenerHandle::Plain(l) => Ok(l
                .accept_with_timeout(timeout)
                .await?
                .map(|connection| DistTransport::plain(connection, io_accounting))),
            DistListenerHandle::Tls(l) => Ok(l
                .accept_with_timeout(timeout)
                .await?
                .map(|connection| DistTransport::tls(connection, io_accounting))),
            DistListenerHandle::PlainNoEpmd(l) => Ok(l
                .accept_with_timeout(timeout)
                .await?
                .map(|connection| DistTransport::plain(connection, io_accounting))),
            DistListenerHandle::TlsNoEpmd(l) => {
                match tokio::time::timeout(timeout, l.accept()).await {
                    Ok(result) => Ok(Some(DistTransport::tls(
                        result.map_err(DistError::from)?,
                        io_accounting,
                    ))),
                    Err(_) => Ok(None),
                }
            }
        }
    }
}

impl From<DistListener> for DistListenerHandle {
    fn from(l: DistListener) -> Self {
        DistListenerHandle::Plain(Box::new(l))
    }
}

impl From<TlsDistListener> for DistListenerHandle {
    fn from(l: TlsDistListener) -> Self {
        DistListenerHandle::Tls(Box::new(l))
    }
}

impl From<DistListenerNoEpmd> for DistListenerHandle {
    fn from(l: DistListenerNoEpmd) -> Self {
        DistListenerHandle::PlainNoEpmd(Box::new(l))
    }
}

impl From<TlsDistListenerNoEpmd> for DistListenerHandle {
    fn from(l: TlsDistListenerNoEpmd) -> Self {
        DistListenerHandle::TlsNoEpmd(Box::new(l))
    }
}

#[cfg(test)]
mod selected_prepared_accounting_tests {
    use super::*;
    use crate::DistOutQueue;
    use erly_erldist::{
        Connection, DFlags, PreencodedEtfTerm, PreparedDistSend, PreparedDistSendTarget,
    };
    use erly_symbols::{Atom, Pid};

    #[test]
    fn prepared_frame_counts_io_once_without_driving_output_watermark() {
        let node = Atom::known("selected@localhost");
        let from = Pid::new(node.clone(), 1, 0, 1);
        let to = Pid::new(node, 2, 0, 1);
        let message = PreencodedEtfTerm::try_from_chunks(vec![vec![97, 42].into_boxed_slice()])
            .expect("one valid SMALL_INTEGER_EXT body");
        let connection = Connection::establish(DFlags::default(), 1, 1);
        let frame = connection
            .prepare_preencoded_send(PreparedDistSend::new(
                from,
                PreparedDistSendTarget::Pid {
                    pid: to,
                    priority: false,
                },
                None,
                message,
            ))
            .expect("prepare selected frame");
        let wire_len = frame.remaining_len();
        let io = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
        let queue = DistOutQueue::new(1, None);
        let shared = queue.shared();
        let observer = StatIoObserver::with_out_queue(Arc::clone(&io), shared.clone());

        observer.on_outbound_prepared(&frame);

        assert_eq!(io.totals(), (0, wire_len as u64));
        assert_eq!(shared.queue_size(), 0);
        assert_eq!(shared.busy_edges(), 0);
    }
}
