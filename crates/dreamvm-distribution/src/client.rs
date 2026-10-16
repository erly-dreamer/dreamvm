//! Outbound Erlang distribution connections.
//!
//! [`DistClient`] resolves peers through EPMD or a supplied socket address,
//! performs the initiator side of the distribution handshake, and exposes the
//! established [`PeerConnection`] used to send and receive control messages.
//! The caller may use the client's simple stored-connection API or place
//! returned peers in the unified pool owned by `dreamvm-node`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{DistMonitorTarget, OffVmRemoteChannelTarget};
// `DistEvent` from `erly_erldist_tokio` is the wire-level event (Message / Closed / Tick).
#[cfg(test)]
use dreamvm_resources::{DistEvent as DreamDistEvent, DistInbox};
use dreamvm_resources::{DistInboxSender, DistMonitorRecipient};

use dreamvm_term::OwnedTerm;
use dreamvm_term::{
    ExternalNodeLease, NodeIdentityReservation, Pid as DreamPid, Ref as DreamRef, VmIdentityDomain,
    VmIdentityIncarnationToken, VmIdentityLifecycleError, VmWireIdentity,
};
use erly_erldist::AltactTarget;

use erly_erldist::{
    PreparedDistFrame, PreparedDistSend, PreparedDistSendFailure, PreparedDistSendFailureKind,
    PreparedDistSendTarget, PreparedDistSpawnReply, PreparedDistSpawnReplyFailure,
    PreparedDistSpawnRequest, PreparedDistSpawnRequestFailure, PreparedDistSpawnRequestFailureKind,
    PreparedFrameCommitFailure,
};
use erly_erldist_tls_tokio::{
    TlsConnectOptions, connect as tls_connect, connect_at as tls_connect_at,
};
use erly_erldist_tokio::{
    ConnectOptions, DFlag, DFlags, DistEvent, DistMessage, DynamicNameAdmission, HandshakeIdentity,
    HandshakeRole, MonitorTarget, connect, connect_at,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::dist_link_table::{
    DistLinkTable, DistLocalMonitorRecipient, DistLocalMonitorTable, DistMonitorTable, exit_signal,
    monitor_exit_signal,
};
use crate::dist_out_queue::DistOutQueue;
use crate::error::DistError;
use crate::router::{prepare_dist_event_for_recipient, validate_peer_bound_control_source};

use crate::term_conv::owned_to_etf;
use crate::tls_config::DistTlsConfig;
use crate::transport::DistTransport;

type PendingLocalIdentityReservation = Arc<Mutex<Option<NodeIdentityReservation>>>;

pub(crate) fn default_dflags(published: bool) -> DFlags {
    let mut bits = DFlag::BigCreation.bits()
        | DFlag::Mandatory25Digest.bits()
        | DFlag::V4Nc.bits()
        | DFlag::DistHdrAtomCache.bits()
        | DFlag::ExitPayload.bits()
        | DFlag::UnlinkId.bits()
        | DFlag::SendSender.bits()
        | DFlag::BigSeqTraceLabels.bits() // allow non-small seq_trace labels on the wire
        | DFlag::UnicodeIo.bits() // preserve modern encoded remote I/O requests
        | DFlag::Alias.bits() // DOP_ALIAS_SEND (op 33): cross-node alias delivery
        | DFlag::Spawn.bits() // DOP_SPAWN_REQUEST / DOP_SPAWN_REPLY
        | DFlag::DistMonitor.bits() // cross-node pid monitors
        | DFlag::DistMonitorName.bits() // registered-name cross-node monitors
        | DFlag::Fragments.bits() // send fragmentation and inbound reassembly
        | DFlag::AltactSig.bits(); // OTP-28+ unified signal (op 37)
    if published {
        bits |= DFlag::Published.bits();
    }
    DFlags::from_bits(bits)
}

/// Why a peer connection went down, mapped from erly's wire `NodeDownReason`.
///
/// DREAM's projection of `erly_erldist::NodeDownReason`, so the node
/// coordinator can map a disconnect to the correct link/monitor-exit reason
/// and `monitor_nodes` `nodedown_reason` without depending on `erly-erldist`
/// directly. The distinction the nodedown fan-out keys on:
///
/// - the `monitor_nodes` `nodedown_reason` info-field distinguishes all four
///   causes; and
/// - the local link/monitor exit reason is `noconnection` for every one of
///   them, including a tick timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeDownCause {
    /// The peer closed the connection (EOF / reset / undecodable frame).
    /// OTP `nodedown_reason`: `connection_closed`. Local exit reason:
    /// `noconnection`.
    ConnectionClosed,
    /// No inbound traffic (not even a keepalive tick) arrived within
    /// `net_ticktime`; the peer is presumed dead. OTP `nodedown_reason`:
    /// `net_tick_timeout`. Local exit reason: `noconnection`.
    NetTickTimeout,
    /// Sending a keepalive tick failed. OTP `nodedown_reason`:
    /// `{send_net_tick_failed, _}`. Local exit reason: `noconnection`.
    SendNetTickFailed,
    /// erly surfaced a fatal `BadFrame` (an unsupported / undecodable control
    /// op) rather than a typed close. Folds to `noconnection` like a closed
    /// connection: there is no live peer to talk to once a frame is
    /// unparseable.
    BadFrame,
}

impl NodeDownCause {
    /// The local link/monitor exit-reason atom name for this cause.
    ///
    /// Always `noconnection`. A process linked to or monitoring a pid on the
    /// dead peer cannot tell one connection-loss cause from another: OTP's
    /// connection-down teardown hardcodes the reason
    /// (`dist.c` `monitor_connection_down` sends `am_noconnection`, and
    /// `link_connection_down` calls
    /// `erts_proc_sig_send_link_exit_noconnection`), and the cause reaches
    /// only `monitor_nodes` subscribers through the `nodedown_reason`
    /// info-field.
    pub fn exit_reason_atom(self) -> &'static str {
        match self {
            NodeDownCause::NetTickTimeout
            | NodeDownCause::ConnectionClosed
            | NodeDownCause::SendNetTickFailed
            | NodeDownCause::BadFrame => "noconnection",
        }
    }
}

/// Result of routing a poll cycle's events for one peer.
pub struct PollOutcome {
    /// Number of messages/signals routed this cycle.
    pub routed: usize,
    /// `Some(cause)` if the connection closed (or hit a fatal bad frame) and
    /// the caller should run the nodedown fan-out then drop the peer.
    pub closed: Option<NodeDownCause>,
}

/// Rejected input remains caller-owned; an already admitted head stays in its peer.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct RouteEventsFailure {
    /// The exact admission or routing failure.
    pub error: DistError,
    /// Incoming events which were never installed into this peer's source.
    pub unadmitted_events: Vec<DistEvent>,
}

#[cfg(test)]
thread_local! {
    static INBOUND_PRECOMMIT_RESERVATION_REFUSAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct PreparedInboundEvent {
    events: Vec<dreamvm_resources::DistEvent>,
    monitor_exit: Option<DreamRef>,
}

enum InboundRelationship {
    None,
    Link {
        local: DreamPid,
        remote: ErlPid,
    },
    Unlink {
        local: DreamPid,
        remote: ErlPid,
    },
    Monitor {
        reference: ErlRef,
        target: DreamPid,
        watcher: ErlPid,
    },
    NamedMonitor {
        reference: ErlRef,
        name: Atom,
        watcher: ErlPid,
    },
    Demonitor(ErlRef),
}

/// A live distribution connection to one peer node.
pub struct PeerConnection {
    /// The underlying async distribution transport: plaintext
    /// (`erly-erldist-tokio`) or TLS (`erly-erldist-tls-tokio`). Both drive the
    /// identical dist handshake + ETF codec, so every field/method below is
    /// transport-blind (see [`DistTransport`]).
    conn: DistTransport,
    /// The peer's creation number, negotiated in the handshake.
    pub peer_creation: u32,
    /// The capability flags negotiated during the handshake.
    pub negotiated_flags: DFlags,
    /// Distribution-level link table for this connection: `(local_pid,
    /// remote_pid)` pairs that the node walks on local process exit to send
    /// the reverse `DOP_EXIT`.  Populated from inbound `LINK`; consumed by the
    /// node coordinator's exit path (see `DistLinkTable::links_to_notify`).
    pub dist_links: DistLinkTable,
    /// Distribution-level monitor table for this connection: `(ref, local_pid,
    /// remote_watcher)` for the reverse `DOP_MONITOR_P_EXIT` on local exit.
    /// Populated from inbound `MONITOR_P`; consumed by the node exit path.
    pub dist_monitors: DistMonitorTable,
    /// Distribution-level *local-origin* monitor table: `(ref, local_watcher,
    /// remote_target)` for monitors a local process placed on a remote one
    /// across this connection. The directional mirror of `dist_monitors`,
    /// consumed by the nodedown fan-out: on disconnect each local watcher
    /// gets a local `DOWN` with reason `noconnection`. Populated by
    /// [`PeerConnection::record_local_monitor`] when DREAM sends an outbound
    /// `MONITOR_P` (the dist `monitor/2` BIF surface drives this).
    pub local_monitors: DistLocalMonitorTable,
    /// The `+zdbbl` distribution output-queue back-pressure state for this peer.
    ///
    /// Every outbound message frame's wire bytes feed [`DistOutQueue`]'s
    /// watermark via the connection's traffic observer; a frame that crosses the
    /// busy limit records a `busy_dist_port` suspend the scheduler drains via
    /// [`Self::take_busy_dist_suspends`]. See [`crate::dist_out_queue`].
    pub out_queue: DistOutQueue,
    /// Process-wide liveness for this exact peer node/creation.
    _peer_identity_lease: ExternalNodeLease,
    /// A dynamic local identity admitted before the challenge reply but not yet
    /// adopted by the owning VM domain.
    pending_local_activation: Option<NodeIdentityReservation>,
    teardown_pending: bool,
    inbound_domain: Option<VmIdentityDomain>,
    controller_id: Option<u64>,
    retained_decoded: Option<std::vec::IntoIter<DistEvent>>,
    retained_destination: Option<VmIdentityDomain>,
    retained_head: Option<DistEvent>,
    retained_projection: Option<PreparedInboundEvent>,
}

/// Admission failure for an identity-only group-leader control.
#[doc(hidden)]
#[derive(Debug)]
pub enum GroupLeaderControlFailure {
    /// No frame was enqueued because notification storage was unavailable.
    NotificationStorage,
    /// The exact operation remains uninstalled and may retry resource refusal.
    BeforeEnqueue(DistError),
    /// The frame was enqueued; transport failure must not replay it.
    Installed(DistError),
}

impl GroupLeaderControlFailure {
    /// Whether a resource refusal leaves this valid control retryable.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::NotificationStorage
                | Self::BeforeEnqueue(DistError::DynamicNameAdoptionPending)
                | Self::BeforeEnqueue(DistError::Connection(
                    erly_erldist_tokio::DistTokioError::WriteBufferFull { .. }
                ))
                | Self::BeforeEnqueue(DistError::Tls(
                    erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. }
                ))
        )
    }
}

/// Failure to commit one selected prepared send to its exact live peer.
#[doc(hidden)]
#[derive(Debug)]
pub enum SelectedPreparedSendCommitFailure<PublicationError> {
    /// The peer became unroutable before the exact frame was admitted.
    Routability {
        /// Typed routability failure.
        error: DistError,
        /// Exact uninstalled frame.
        frame: PreparedDistFrame,
    },
    /// Scheduler notification storage could not be reserved before caller
    /// publication. The exact frame remains uninstalled.
    BackpressureStorage {
        /// Exact uninstalled frame.
        frame: PreparedDistFrame,
    },
    /// Admission or caller publication rejected before frame installation.
    Precommit(PreparedFrameCommitFailure<PublicationError>),
    /// The frame was installed, but the immediate bounded flush found a dead
    /// transport. The send must never be replayed.
    Installed(DistError),
}

/// Failure to commit one prepared spawn reply and its connection
/// relationships as a single publication.
#[doc(hidden)]
#[derive(Debug)]
pub enum SelectedPreparedSpawnReplyCommitFailure<PublicationError> {
    /// Link or monitor storage could not be reserved before publication.
    RelationshipStorage {
        /// Exact uninstalled reply frame.
        frame: PreparedDistFrame,
    },
    /// The common prepared-frame admission failed.
    Send(SelectedPreparedSendCommitFailure<PublicationError>),
}

impl PeerConnection {
    fn ensure_routable(&self) -> Result<(), DistError> {
        if self.teardown_pending {
            return Err(DistError::NoConnection {
                node: self.conn.peer_name(),
            });
        }
        if self.pending_local_activation.is_some() {
            return Err(DistError::DynamicNameAdoptionPending);
        }
        Ok(())
    }

    /// Stop this exact source from admitting further traffic during teardown.
    #[doc(hidden)]
    pub fn quarantine_for_teardown(&mut self) {
        self.teardown_pending = true;
    }

    /// Validate the exact peer before a caller moves segmented ETF terms into
    /// the prepared-send source.
    #[doc(hidden)]
    pub fn preflight_selected_preencoded_send(&self) -> Result<(), DistError> {
        self.ensure_routable()
    }

    /// Compute the exact combined ETF term allowance for one selected send.
    #[doc(hidden)]
    pub fn selected_preencoded_send_term_budget(
        &self,
        from: &erly_symbols::Pid,
        target: &PreparedDistSendTarget,
        traced: bool,
    ) -> Result<usize, PreparedDistSendFailureKind> {
        self.conn.prepared_send_term_budget(from, target, traced)
    }

    /// Compute the exact combined ETF allowance for one selected spawn request.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn selected_preencoded_spawn_request_term_budget(
        &self,
        request_id: &erly_symbols::Ref,
        from: &erly_symbols::Pid,
        group_leader: &erly_symbols::Pid,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Result<usize, PreparedDistSpawnRequestFailureKind> {
        self.conn.prepared_spawn_request_term_budget(
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
        )
    }

    /// Frame one segmented ETF send through this exact negotiated peer.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_selected_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure> {
        self.conn.prepare_preencoded_send(send)
    }

    /// Frame one selected spawn request through this exact negotiated peer.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_selected_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure> {
        self.conn.prepare_preencoded_spawn_request(request)
    }

    /// Frame one spawn reply through this exact negotiated peer.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_selected_preencoded_spawn_reply(
        &self,
        reply: PreparedDistSpawnReply,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnReplyFailure> {
        self.conn.prepare_preencoded_spawn_reply(reply)
    }

    /// Atomically publish successful spawn relationships and the prepared
    /// reply frame.
    ///
    /// Every fallible relationship reservation occurs before the frame
    /// admission invokes `publish`. The closure itself only pushes into the
    /// reserved tables, so link/monitor visibility and frame installation
    /// share one irreversible boundary.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub fn commit_selected_prepared_spawn_reply<PublicationError>(
        &mut self,
        frame: PreparedDistFrame,
        child: Option<&DreamPid>,
        remote_requester: &ErlPid,
        request_ref: &ErlRef,
        link_setup: bool,
        monitor_setup: bool,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), SelectedPreparedSpawnReplyCommitFailure<PublicationError>> {
        if let Err(error) = self.ensure_routable() {
            return Err(SelectedPreparedSpawnReplyCommitFailure::Send(
                SelectedPreparedSendCommitFailure::Routability { error, frame },
            ));
        }
        if let Some(child) = child {
            if link_setup
                && self
                    .dist_links
                    .try_reserve_insert(child, remote_requester)
                    .is_err()
            {
                return Err(SelectedPreparedSpawnReplyCommitFailure::RelationshipStorage { frame });
            }
            if monitor_setup && self.dist_monitors.try_reserve_insert(request_ref).is_err() {
                return Err(SelectedPreparedSpawnReplyCommitFailure::RelationshipStorage { frame });
            }
        }
        if self
            .out_queue
            .reserve_prepared_frame_notifications(None)
            .is_err()
        {
            return Err(SelectedPreparedSpawnReplyCommitFailure::Send(
                SelectedPreparedSendCommitFailure::BackpressureStorage { frame },
            ));
        }

        let queued_len = frame.remaining_len() as u64;
        let links = &mut self.dist_links;
        let monitors = &mut self.dist_monitors;
        self.conn
            .enqueue_prepared_with(frame, || {
                publish()?;
                if let Some(child) = child {
                    if link_setup {
                        links.insert_prepared(child.clone(), remote_requester.clone());
                    }
                    if monitor_setup {
                        monitors.insert_prepared(
                            request_ref.clone(),
                            child.clone(),
                            remote_requester.clone(),
                        );
                    }
                }
                Ok(())
            })
            .map_err(|failure| {
                SelectedPreparedSpawnReplyCommitFailure::Send(
                    SelectedPreparedSendCommitFailure::Precommit(failure),
                )
            })?;
        self.out_queue.note_frame_queued(None, queued_len);
        self.conn.try_flush().map_err(|error| {
            SelectedPreparedSpawnReplyCommitFailure::Send(
                SelectedPreparedSendCommitFailure::Installed(error),
            )
        })?;
        self.out_queue
            .reconcile_flushed(self.conn.pending_write_bytes() as u64);
        Ok(())
    }

    /// Admit one prepared FIFO head, run its irreversible publication exactly
    /// once, install it, and advance at most one bounded transport segment.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn commit_selected_prepared_send<PublicationError>(
        &mut self,
        frame: PreparedDistFrame,
        from: Option<&DreamPid>,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), SelectedPreparedSendCommitFailure<PublicationError>> {
        if let Err(error) = self.ensure_routable() {
            return Err(SelectedPreparedSendCommitFailure::Routability { error, frame });
        }
        if self
            .out_queue
            .reserve_prepared_frame_notifications(from)
            .is_err()
        {
            return Err(SelectedPreparedSendCommitFailure::BackpressureStorage { frame });
        }
        let queued_len = frame.remaining_len() as u64;
        self.conn
            .enqueue_prepared_with(frame, publish)
            .map_err(SelectedPreparedSendCommitFailure::Precommit)?;
        self.out_queue.note_frame_queued(from, queued_len);
        self.conn
            .try_flush()
            .map_err(SelectedPreparedSendCommitFailure::Installed)?;
        self.out_queue
            .reconcile_flushed(self.conn.pending_write_bytes() as u64);
        Ok(())
    }

    /// Change the tick time used by this live peer connection.
    ///
    /// # Errors
    ///
    /// Returns a typed transport error when the derived cadence is invalid.
    pub fn set_net_ticktime(&mut self, net_ticktime: std::time::Duration) -> Result<(), DistError> {
        self.conn.set_net_ticktime(net_ticktime)
    }

    /// Current dead-peer timeout used by this live peer connection.
    pub fn net_ticktime(&self) -> std::time::Duration {
        self.conn.net_ticktime()
    }

    /// Current periodic tick cadence used by this live peer connection.
    pub fn tick_interval(&self) -> std::time::Duration {
        self.conn.tick_interval()
    }

    /// Queue the auxiliary tick used during a net-ticktime transition.
    ///
    /// OTP skips only visible peers which already have pending output. Idle
    /// visible peers and every hidden peer receive a tick. This method never
    /// touches the socket; the serve-loop backstop flush drives the frame.
    /// Returns `true` when a tick was queued and `false` for the visible-busy
    /// skip case.
    ///
    /// # Errors
    ///
    /// Returns a typed transport error when the connection is closed.
    pub fn enqueue_aux_tick(&mut self) -> Result<bool, DistError> {
        self.conn.enqueue_aux_tick()
    }

    /// Assemble a `PeerConnection` from a freshly handshaked transport, wiring
    /// the `+zdbbl` distribution output-queue back-pressure.
    ///
    /// Mints the distribution controller port (OTP `dep->cid`, reported as the
    /// `Port` element of the `busy_dist_port` monitor message) from the local
    /// node admission identity and builds the [`DistOutQueue`]. Both
    /// transports drive that watermark through the accumulating producer (the
    /// send path's `note_frame_queued` / `reconcile_flushed`), so no per-frame
    /// traffic observer is attached here; see the body.
    pub(crate) fn assemble(
        conn: DistTransport,
        peer_creation: u32,
        local_creation: u32,
        local_node: Option<Atom>,
        negotiated_flags: DFlags,
        busy_limit: u64,
    ) -> Self {
        let peer_identity_lease = ExternalNodeLease::acquire(conn.peer_name(), peer_creation);
        // Node admission supplies the canonical local controller ID. A
        // handshaked but unadmitted transport has no controller notification.
        let _ = (local_node, local_creation);
        let out_queue = DistOutQueue::new(busy_limit, None);
        // Both transports use the accumulating producer (plaintext via erly's
        // non-blocking `try_flush`, TLS via the rustls non-blocking flush).
        // Selected prepared sends drive the `+zdbbl` watermark explicitly via
        // `note_frame_queued` (up-crossing) and `reconcile_flushed`
        // (down-crossing) off the transport's real pending bytes. The
        // accounting-only traffic observer installed with the transport still
        // feeds `statistics(io)`.
        PeerConnection {
            conn,
            peer_creation,
            negotiated_flags,
            dist_links: DistLinkTable::new(),
            dist_monitors: DistMonitorTable::new(),
            local_monitors: DistLocalMonitorTable::new(),
            out_queue,
            _peer_identity_lease: peer_identity_lease,
            pending_local_activation: None,
            teardown_pending: false,
            inbound_domain: None,
            controller_id: None,
            retained_decoded: None,
            retained_destination: None,
            retained_head: None,
            retained_projection: None,
        }
    }

    /// Attach the dynamic local identity admitted during this connection's
    /// handshake.
    fn with_pending_local_activation(
        mut self,
        reservation: Option<NodeIdentityReservation>,
    ) -> Self {
        self.pending_local_activation = reservation;
        self
    }

    /// The peer node name negotiated by this connection.
    #[must_use]
    pub fn peer_name(&self) -> NodeName {
        self.conn.peer_name()
    }

    /// Whether this connection uses TLS.
    #[must_use]
    pub fn is_tls(&self) -> bool {
        self.conn.is_tls()
    }

    /// Bytes still queued in the transport write buffer.
    #[must_use]
    pub fn pending_write_bytes(&self) -> usize {
        self.conn.pending_write_bytes()
    }

    /// Whether one selected segmented send still owns this peer's adapter head.
    #[doc(hidden)]
    pub fn has_pending_selected_prepared_write(&self) -> bool {
        self.conn.has_pending_prepared_write()
    }

    /// Gracefully close this connection, including a quarantined NameMe dial.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the underlying transport's close-flush write fails.
    pub async fn close(self) -> Result<(), DistError> {
        self.conn.close().await
    }

    /// The dynamic identity retained by this connection before activation.
    ///
    /// A connection with a pending identity is quarantined: all send, poll,
    /// routing, and flush primitives return
    /// [`DistError::DynamicNameAdoptionPending`].
    #[doc(hidden)]
    #[must_use]
    pub fn pending_local_identity(&self) -> Option<VmWireIdentity> {
        self.pending_local_activation
            .as_ref()
            .map(NodeIdentityReservation::wire_identity)
    }

    /// Atomically activate and release a quarantined dynamic connection.
    ///
    /// The pending marker is cleared only after `domain` accepts the exact
    /// retained reservation for `owner`. A wrong-domain token or a commit race
    /// therefore leaves the connection quarantined and unusable.
    #[doc(hidden)]
    pub fn activate_pending_local_identity(
        &mut self,
        domain: &VmIdentityDomain,
        owner: &VmIdentityIncarnationToken,
    ) -> Result<Option<VmWireIdentity>, VmIdentityLifecycleError> {
        let Some(reservation) = self.pending_local_activation.as_mut() else {
            return Ok(None);
        };
        let identity = reservation.wire_identity();
        domain.activate_distribution(owner, reservation)?;
        // NameMe assembly deliberately omits the local dist port while the
        // exact identity reservation is pending. `Port::external` would acquire
        // that same process-wide pair and displace the reservation before this
        // commit. Activation is the first point where the domain can mint the
        // controller port with exact local provenance.
        if let Some(id) = self.controller_id {
            let port = domain
                .mint_port(id)
                .expect("activated domain mints the admitted in-range controller ID");
            self.out_queue.retain_controller_port(port);
        }
        self.pending_local_activation = None;
        Ok(Some(identity))
    }

    /// Drain the `busy_dist_port` suspends recorded on this connection since the
    /// last drain: `(SusPid, DistPort)` pairs for senders that crossed the
    /// `+zdbbl` busy limit. Cleared by the drain.
    ///
    /// The scheduler-facing accessor mirroring
    /// `dreamvm_port::PortTable::take_busy_suspends`: the daemon loop drains this
    /// once per cycle and, when `system_monitor` has the `busy_dist_port` flag,
    /// routes each as a [`dreamvm_resources::DistEvent::BusyDistPort`] the
    /// scheduler applies into a `{monitor, SusPid, busy_dist_port, DistPort}`.
    pub fn take_busy_dist_suspends(&mut self) -> Vec<(DreamPid, dreamvm_term::Port)> {
        self.out_queue.take_suspends()
    }

    /// Drain the TRUE `busy_dist_port` parks recorded on this connection since
    /// the last drain (accumulating-producer model): `(SusPid, DistPort)` pairs
    /// for senders the scheduler must suspend off the run queue until the peer's
    /// queue drains. Cleared by the drain.
    ///
    /// The suspend-side companion of [`Self::take_busy_dist_suspends`] (which is
    /// the `system_monitor`-only hook): the daemon loop routes each as a
    /// [`dreamvm_resources::DistEvent::SuspendDistSender`] the scheduler applies
    /// through its resident owner.
    pub fn take_busy_dist_parks(&mut self) -> Vec<(DreamPid, dreamvm_term::Port)> {
        self.out_queue.take_parks()
    }

    /// Drain the `busy_dist_port` resume crossings recorded on this connection
    /// since the last drain (accumulating-producer model): the `DistPort`s whose
    /// outbound queue drained below `+zdbbl / 2`, so every parked sender resumes.
    /// Cleared by the drain.
    ///
    /// The down-crossing companion of [`Self::take_busy_dist_parks`]: the daemon
    /// loop routes each as a [`dreamvm_resources::DistEvent::ResumeDistSenders`]
    /// the scheduler applies through its resident owner.
    pub fn take_busy_dist_resumes(&mut self) -> Vec<dreamvm_term::Port> {
        self.out_queue.take_resumes()
    }

    /// Serve-loop backstop drain (accumulating producer): push whatever the
    /// socket will accept right now with a NON-BLOCKING `try_flush`, then
    /// reconcile the `+zdbbl` watermark down to the transport's real pending
    /// bytes, recording a resume once the queue drains below `+zdbbl / 2`.
    ///
    /// The daemon serve loop calls this once per cycle so a peer that was busy
    /// and has since started reading drains and RESUMES its parked senders on the
    /// same cycle it caught up, without any sender having to send again.
    /// Reconciling off `pending_write_bytes` (rather than this call's `try_flush`
    /// return alone) also absorbs any bytes erly's `poll` flushed on the read
    /// path, so the watermark can never get stuck busy after the buffer genuinely
    /// emptied.
    ///
    /// Both transports accumulate: plaintext via erly's non-blocking `try_flush`,
    /// TLS via the rustls non-blocking flush (which drives rustls' encrypt path
    /// with WouldBlock tolerated). A transport write error surfaces as `Err`; the
    /// caller folds it to a peer close exactly as a failed `poll`/`send` would.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the non-blocking transport write fails.
    pub fn backstop_flush(&mut self) -> Result<(), DistError> {
        self.ensure_routable()?;
        self.conn.try_flush()?;
        self.out_queue
            .reconcile_flushed(self.conn.pending_write_bytes() as u64);
        Ok(())
    }

    /// Set this connection's `+zdbbl` distribution buffer busy limit (bytes).
    pub fn set_dist_buf_busy_limit(&self, limit: u64) {
        self.out_queue.set_limit(limit);
    }

    /// Gather available wire events for this connection (the socket-I/O phase),
    /// bounding the inbound read to at most `read_timeout`.
    ///
    /// The *first* of the two phases the concurrent multi-peer driver runs: it
    /// awaits `DistConnection::poll_with_timeout` (which returns promptly with
    /// bytes when the peer is active, or `vec![]` after at most `read_timeout`
    /// of silence) and hands back the raw decoded events. It touches only the
    /// socket, never resident state, so the node coordinator can drive this
    /// phase across *all* pool peers concurrently with a short `read_timeout`
    /// (`futures::future::join_all`): a quiet peer returns its empty slice
    /// quickly rather than blocking the join for a full tick interval, so an
    /// active peer's traffic is observed promptly. The routing phase
    /// ([`route_events_to_inbox`](Self::route_events_to_inbox)) then runs
    /// sequentially against the retained inbox.
    ///
    /// `read_timeout` is the inbound-read window only; ticks and the dead-peer
    /// deadline are serviced on every call regardless (erly clamps the window to
    /// the tick interval), so polling each peer once per cycle keeps the
    /// connection net-tick-alive.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the underlying transport read fails. A read timeout returns
    /// `Ok(vec![])`, not `Err`.
    pub async fn poll_events(
        &mut self,
        read_timeout: std::time::Duration,
    ) -> Result<Vec<DistEvent>, DistError> {
        self.ensure_routable()?;
        if self.retained_decoded.is_some() || self.retained_head.is_some() {
            return Ok(Vec::new());
        }
        self.conn.poll_with_timeout(read_timeout).await
    }

    /// Match and classify a local-origin monitor without retiring its entry.
    ///
    /// The entry remains live until payload decoding has produced an inbox
    /// event. Decode failure can therefore fall back to node-down completion.
    /// Matching includes the watcher as well as the ref: OTP routes the signal
    /// to the encoded local watcher before looking up that watcher's monitor.
    fn monitor_exit_route(
        &self,
        message: &DistMessage,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Option<(DreamRef, DistMonitorRecipient)>, DistError> {
        let (wire_watcher, ref_) = match message {
            DistMessage::MonitorPExit { to, ref_, .. }
            | DistMessage::PayloadMonitorPExit { to, ref_, .. } => (to, ref_),
            _ => return Ok(None),
        };
        let Some(ref_) = self.canonical_local_monitor_ref(ref_, identity_domain)? else {
            return Ok(None);
        };
        let Some(entry) = self.local_monitors.entry(&ref_) else {
            return Ok(None);
        };
        let recipient = match &entry.recipient {
            DistLocalMonitorRecipient::Process(expected) => {
                let actual = identity_domain.classify_pid(wire_watcher.clone(), None)?;
                if actual.local_parts(identity_domain).is_none() || &actual != expected {
                    return Ok(None);
                }
                DistMonitorRecipient::Process(expected.clone())
            }
            DistLocalMonitorRecipient::ChannelAlias {
                wire_watcher: expected,
            } => {
                if wire_watcher != &expected.to_erly() {
                    return Ok(None);
                }
                DistMonitorRecipient::ChannelAlias
            }
        };
        Ok(Some((ref_, recipient)))
    }

    /// Classify a peer-echoed wire ref for the connection's local monitor table.
    ///
    /// Exact-current values become Internal refs in `identity_domain` and match
    /// the retained provenance-bearing key. Stale or foreign incarnations stay
    /// External and cannot acquire local monitor authority through matching
    /// node text.
    fn canonical_local_monitor_ref(
        &self,
        wire_ref: &ErlRef,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Option<DreamRef>, DistError> {
        let classified = identity_domain.classify_ref(wire_ref.clone(), None)?;
        if classified.local_parts(identity_domain).is_none() {
            return Ok(None);
        }
        Ok(self
            .local_monitors
            .contains(&classified)
            .then_some(classified))
    }

    /// Route a batch of gathered events through a persistent [`DistInboxSender`].
    ///
    /// This method does not mutate resident state inline. It pushes each
    /// decoded [`dreamvm_resources::DistEvent`] onto the inbox, and the
    /// scheduler applies it at slot entry.
    ///
    /// # Wire-level replies
    ///
    /// Two message types require immediate wire replies that cannot wait for
    /// the scheduler drain:
    ///
    /// - **`UNLINK_ID_ACK`**: the OTP-23 unlink protocol requires an ACK per
    ///   UNLINK_ID; the ACK is emitted optimistically (even if the local pid
    ///   has already exited -- a dead link's ack is harmless because the
    ///   remote already tore down the link state on the UNLINK_ID send).
    /// - **`MONITOR_P_EXIT noproc`**: when a remote process monitors a local
    ///   pid that is absent, OTP replies immediately with `noproc`. In the
    ///   inbox path has no resident authority with which to check pid liveness.
    ///   The `DistEvent::MonitorP` is pushed to the scheduler as normal;
    ///   `apply_dist_events` checks pid liveness and, when the target is absent,
    ///   parks a reply on `pending_dist_replies`. The daemon drains this queue
    ///   via `flush_pending_dist_noproc_replies`, which ultimately calls
    ///   `PeerConnection::send_monitor_p_exit_noproc` to send the wire frame and
    ///   remove the optimistic `dist_monitors` entry.
    ///
    /// # Connection-level recording
    ///
    /// Event projection, identity admission, and all queue and relationship
    /// reservations finish first. An infallible source commit records the
    /// connection relationship and publishes its event under the inbox lock.
    /// Resident writes occur in the scheduler.
    ///
    /// # Return value
    ///
    /// Returns a [`PollOutcome`] where `routed` counts events pushed onto the
    /// inbox (one per wire message that produced a `dreamvm_resources::DistEvent`). Events
    /// for which `collect_dist_events` returned `false` (deferred ops,
    /// conversion errors) do not count.
    ///
    /// # Errors
    ///
    /// Returns [`RouteEventsFailure`] with the exact routing error. Its
    /// `unadmitted_events` contains any incoming batch rejected before source
    /// installation. An installed head and suffix remain owned by this peer.
    /// [`DistError::InboundStorageCapacity`] and node-entry capacity refusal
    /// occur before relationship mutation or inbox publication and permit retry.
    /// Malformed control identities remain available for connection teardown.
    /// Atom-table exhaustion and a physical unlink-ack transport failure return
    /// a closed [`PollOutcome`]; a published event is never replayed.
    pub async fn route_events_to_inbox(
        &mut self,
        events: Vec<DistEvent>,
        inbox: &DistInboxSender,
        atom_table: &Arc<AtomTable>,
    ) -> Result<PollOutcome, RouteEventsFailure> {
        self.install_decoded_events(events, inbox.identity_domain())?;
        self.retry_decoded_events_to_inbox(inbox, atom_table)
            .await
            .map_err(|error| RouteEventsFailure {
                error,
                unadmitted_events: Vec::new(),
            })
    }

    /// Bind inbound routing and the distribution controller to their owning VM.
    ///
    /// Call this before routing the first decoded batch. The binding survives
    /// batch completion and cannot be replaced by another VM. Controller
    /// qualification preserves queued bytes and existing busy notifications.
    ///
    /// # Errors
    ///
    /// Returns [`DistError::InboundDestinationChanged`] for another VM owner,
    /// or [`DistError::ControllerIdentity`] if the VM cannot mint its controller.
    pub fn bind_inbound_domain(&mut self, domain: &VmIdentityDomain) -> Result<(), DistError> {
        if self
            .inbound_domain
            .as_ref()
            .is_some_and(|owner| !owner.same_vm(domain))
        {
            return Err(DistError::InboundDestinationChanged);
        }
        self.out_queue
            .bind_controller_domain(domain, self.controller_id)?;
        self.inbound_domain = Some(domain.clone());
        Ok(())
    }

    /// Whether node admission already supplied the original controller ID.
    #[doc(hidden)]
    pub fn has_controller_id(&self) -> bool {
        self.controller_id.is_some()
    }

    /// Retain one ID consumed from the VM's canonical Port allocator.
    ///
    /// # Panics
    ///
    /// Panics if this connection already owns an admitted controller ID.
    #[doc(hidden)]
    pub fn retain_controller_id(&mut self, id: u64) {
        assert!(
            self.controller_id.is_none(),
            "controller admission occurs once"
        );
        self.controller_id = Some(id);
    }

    fn validate_inbound_domain(&self, domain: &VmIdentityDomain) -> Result<(), DistError> {
        match self.inbound_domain.as_ref() {
            Some(owner) if owner.same_vm(domain) => Ok(()),
            Some(_) => Err(DistError::InboundDestinationChanged),
            None => Err(DistError::InboundOwnerUnbound),
        }
    }

    /// Retain one decoded transport batch before any fallible event projection.
    ///
    /// # Errors
    ///
    /// Returns the unadmitted input if the peer is quarantined or already owns
    /// a head or batch. Empty input permits retry of an already retained batch.
    #[doc(hidden)]
    pub fn install_decoded_events(
        &mut self,
        events: Vec<DistEvent>,
        destination: &VmIdentityDomain,
    ) -> Result<(), RouteEventsFailure> {
        if let Err(error) = self.ensure_routable() {
            return Err(RouteEventsFailure {
                error,
                unadmitted_events: events,
            });
        }
        if let Err(error) = self.validate_inbound_domain(destination) {
            return Err(RouteEventsFailure {
                error,
                unadmitted_events: events,
            });
        }
        if self
            .retained_destination
            .as_ref()
            .is_some_and(|owner| !owner.same_vm(destination))
        {
            return Err(RouteEventsFailure {
                error: DistError::InboundDestinationChanged,
                unadmitted_events: events,
            });
        }
        if events.is_empty() {
            return Ok(());
        }
        if self.retained_decoded.is_some() || self.retained_head.is_some() {
            return Err(RouteEventsFailure {
                error: DistError::InboundBatchPending,
                unadmitted_events: events,
            });
        }
        self.retained_destination = Some(destination.clone());
        self.retained_decoded = Some(events.into_iter());
        Ok(())
    }

    /// Retry the exact admitted head before permitting another transport read.
    ///
    /// # Errors
    ///
    /// Resource refusal retains the decoded head, suffix, and any prepared
    /// projection. Protocol failure leaves that same source for quarantined
    /// connection teardown; a successfully published event is never replayed.
    #[doc(hidden)]
    pub async fn retry_decoded_events_to_inbox(
        &mut self,
        inbox: &DistInboxSender,
        atom_table: &Arc<AtomTable>,
    ) -> Result<PollOutcome, DistError> {
        self.ensure_routable()?;
        self.validate_inbound_domain(inbox.identity_domain())?;
        if self
            .retained_destination
            .as_ref()
            .is_some_and(|owner| !owner.same_vm(inbox.identity_domain()))
        {
            return Err(DistError::InboundDestinationChanged);
        }
        let mut routed = 0;
        loop {
            if self.retained_head.is_none() {
                self.retained_head = self.retained_decoded.as_mut().and_then(Iterator::next);
            }
            let Some(head) = self.retained_head.as_ref() else {
                self.retained_decoded = None;
                self.retained_destination = None;
                return Ok(PollOutcome {
                    routed,
                    closed: None,
                });
            };
            match head {
                DistEvent::Message(_) => {
                    let (pushed, closed) = self.route_retained_message(inbox, atom_table)?;
                    routed += usize::from(pushed);
                    if closed.is_some() {
                        return Ok(PollOutcome { routed, closed });
                    }
                }
                DistEvent::Closed { reason } => {
                    let cause = match reason {
                        erly_erldist::NodeDownReason::ConnectionClosed => {
                            NodeDownCause::ConnectionClosed
                        }
                        erly_erldist::NodeDownReason::NetTickTimeout => {
                            NodeDownCause::NetTickTimeout
                        }
                        erly_erldist::NodeDownReason::SendNetTickFailed { .. } => {
                            NodeDownCause::SendNetTickFailed
                        }
                    };
                    return Ok(PollOutcome {
                        routed,
                        closed: Some(cause),
                    });
                }
                DistEvent::BadFrame { source } => {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_spawn_request",
                        peer = %self.conn.peer_name(),
                        ?source,
                        "distribution decoded bad frame; retaining original peer teardown",
                    );
                    return Ok(PollOutcome {
                        routed,
                        closed: Some(NodeDownCause::BadFrame),
                    });
                }
                DistEvent::Tick => {
                    self.retained_head = None;
                }
                DistEvent::FragmentFrame {
                    seq_id,
                    frag_id,
                    is_header,
                } => {
                    tracing::debug!(
                        seq_id,
                        frag_id,
                        is_header,
                        "dist: skipping unnegotiated fragment frame"
                    );
                    self.retained_head = None;
                }
            }
        }
    }

    fn route_retained_message(
        &mut self,
        inbox: &DistInboxSender,
        atom_table: &Arc<AtomTable>,
    ) -> Result<(bool, Option<NodeDownCause>), DistError> {
        let Some(DistEvent::Message(message)) = self.retained_head.as_ref() else {
            unreachable!("message route retains its exact head")
        };
        if self.retained_projection.is_none() {
            let peer_node = self.conn.peer_name();
            validate_peer_bound_control_source(message, &peer_node)?;
            let monitor_exit = self.monitor_exit_route(message, inbox.identity_domain())?;
            let mut events = Vec::new();
            events
                .try_reserve_exact(1)
                .map_err(|_| DistError::InboundStorageCapacity)?;
            let prepared = match prepare_dist_event_for_recipient(
                message,
                atom_table,
                inbox.identity_domain(),
                &peer_node,
                monitor_exit.clone(),
            ) {
                Err(DistError::AtomCapExceeded) => {
                    return Ok((false, Some(NodeDownCause::ConnectionClosed)));
                }
                other => other?,
            };
            if let Some(prepared) = prepared {
                events.push(prepared);
            }
            self.retained_projection = Some(PreparedInboundEvent {
                events,
                monitor_exit: monitor_exit.map(|(reference, _)| reference),
            });
        }
        let projection = self
            .retained_projection
            .as_mut()
            .expect("prepared projection retains the exact head");
        let relationship = Self::reserve_inbound_relationship(
            message,
            projection.events.first(),
            inbox.identity_domain(),
            &mut self.dist_links,
            &mut self.dist_monitors,
        )?;
        #[cfg(test)]
        if INBOUND_PRECOMMIT_RESERVATION_REFUSAL.with(|fault| fault.replace(false)) {
            return Err(DistError::InboundStorageCapacity);
        }
        let pushed = !projection.events.is_empty();
        let acknowledgement = match message.as_ref() {
            DistMessage::UnlinkId { id, from, to } if pushed && *id != 0 => {
                Some((*id, to.clone(), from.clone()))
            }
            _ => None,
        };
        let monitor_exit = projection.monitor_exit.clone();
        let links = &mut self.dist_links;
        let monitors = &mut self.dist_monitors;
        let local_monitors = &mut self.local_monitors;
        let mut retired_monitor = None;
        inbox
            .try_push_batch_with(&mut projection.events, || {
                match relationship {
                    InboundRelationship::None => {}
                    InboundRelationship::Link { local, remote } => {
                        links.insert_prepared(local, remote)
                    }
                    InboundRelationship::Unlink { local, remote } => links.remove(&local, &remote),
                    InboundRelationship::Monitor {
                        reference,
                        target,
                        watcher,
                    } => monitors.insert_prepared(reference, target, watcher),
                    InboundRelationship::NamedMonitor {
                        reference,
                        name,
                        watcher,
                    } => monitors.insert_named_prepared(reference, name, watcher),
                    InboundRelationship::Demonitor(reference) => monitors.remove(&reference),
                }
                if pushed && let Some(reference) = monitor_exit {
                    retired_monitor = local_monitors.remove_entry(&reference);
                }
            })
            .map_err(|_| DistError::InboundStorageCapacity)?;
        if pushed {
            match message.as_ref() {
                DistMessage::SpawnRequest {
                    request_id, from, ..
                } => {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_spawn_request",
                        peer = %self.conn.peer_name(),
                        ?request_id,
                        ?from,
                        "decoded spawn request admitted to original inbox",
                    );
                }
                DistMessage::SpawnReply {
                    request_id,
                    to,
                    flags,
                    ..
                } => {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_spawn_request",
                        peer = %self.conn.peer_name(),
                        ?request_id,
                        ?to,
                        ?flags,
                        "decoded spawn reply admitted to original inbox",
                    );
                }
                _ => {}
            }
        }
        // Retained resources may run destructors. Release the old monitor after
        // the inbox publication lock is gone.
        drop(retired_monitor);
        self.retained_projection = None;
        self.retained_head = None;
        if let Some((id, from, to)) = acknowledgement
            && let Err(error) = self.dispatch_control(DistMessage::UnlinkIdAck { id, from, to })
        {
            match error {
                DistError::Connection(_) | DistError::Tls(_) => {
                    return Ok((pushed, Some(NodeDownCause::ConnectionClosed)));
                }
                other => return Err(other),
            }
        }
        Ok((pushed, None))
    }

    fn reserve_inbound_relationship(
        message: &DistMessage,
        event: Option<&dreamvm_resources::DistEvent>,
        domain: &VmIdentityDomain,
        links: &mut DistLinkTable,
        monitors: &mut DistMonitorTable,
    ) -> Result<InboundRelationship, DistError> {
        use dreamvm_resources::DistEvent as Inbound;
        let relationship = match (message, event) {
            (DistMessage::Link { from, .. }, Some(Inbound::Link { to, .. })) => {
                links
                    .try_reserve_insert(to, from)
                    .map_err(|_| DistError::InboundStorageCapacity)?;
                InboundRelationship::Link {
                    local: to.clone(),
                    remote: from.clone(),
                }
            }
            (DistMessage::UnlinkId { from, .. }, Some(Inbound::Unlink { to, .. })) => {
                InboundRelationship::Unlink {
                    local: to.clone(),
                    remote: from.clone(),
                }
            }
            (
                DistMessage::MonitorP {
                    from,
                    to: MonitorTarget::Pid(_),
                    ref_,
                },
                Some(Inbound::MonitorP { to, .. }),
            ) if to.local_parts(domain).is_some() => {
                monitors
                    .try_reserve_insert(ref_)
                    .map_err(|_| DistError::InboundStorageCapacity)?;
                InboundRelationship::Monitor {
                    reference: ref_.clone(),
                    target: to.clone(),
                    watcher: from.clone(),
                }
            }
            (
                DistMessage::MonitorP {
                    from,
                    to: MonitorTarget::Name(name),
                    ref_,
                },
                Some(Inbound::MonitorPName { .. }),
            ) => {
                monitors
                    .try_reserve_named_insert()
                    .map_err(|_| DistError::InboundStorageCapacity)?;
                InboundRelationship::NamedMonitor {
                    reference: ref_.clone(),
                    name: name.clone(),
                    watcher: from.clone(),
                }
            }
            (DistMessage::DemonitorP { ref_, .. }, _) => {
                InboundRelationship::Demonitor(ref_.clone())
            }
            _ => InboundRelationship::None,
        };
        Ok(relationship)
    }

    /// Record that local `watcher` monitors remote `target` under `ref_`.
    ///
    /// The outbound counterpart of the inbound `MONITOR_P` recording in
    /// [`route_events_to_inbox`](Self::route_events_to_inbox): the dist `monitor/2` BIF surface
    /// calls this when a local process monitors a remote pid, so the nodedown
    /// fan-out can deliver a local `DOWN { reason: noconnection }` to `watcher`
    /// if this connection drops. (The outbound `monitor/2` dist BIF is a
    /// follow-on; this records the durable connection-level state it needs.)
    pub fn record_local_monitor(&mut self, ref_: DreamRef, watcher: DreamPid, target: DreamPid) {
        self.local_monitors.insert(ref_, watcher, target);
    }

    /// Record a channel-owned monitor without sending a wire frame.
    ///
    /// This is the focused-test sibling of [`Self::send_channel_monitor_p`].
    pub fn record_local_channel_monitor(
        &mut self,
        ref_: DreamRef,
        wire_watcher: DreamPid,
        target: DreamPid,
    ) {
        self.local_monitors
            .insert_channel(ref_, wire_watcher, target);
    }

    /// Send `DOP_MONITOR_P` to the peer and record the local-origin monitor.
    ///
    /// This is leg 1 of the dist monitor signal path: when a local process
    /// (`watcher`) calls `erlang:monitor(process, RemotePid)`, DREAM must
    /// send a `DOP_MONITOR_P` to the remote node so it registers the monitor
    /// on the target process.  The connection-level record (`local_monitors`)
    /// drives the nodedown fan-out (leg 4) if the peer drops before the target
    /// exits.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the wire send fails.
    pub async fn send_monitor_p(
        &mut self,
        watcher: &DreamPid,
        target: &DistMonitorTarget,
        ref_: DreamRef,
    ) -> Result<(), DistError> {
        let wire_target = match target {
            DistMonitorTarget::Pid(pid) => MonitorTarget::Pid(pid.to_erly()),
            DistMonitorTarget::Name { name, .. } => MonitorTarget::Name(name.clone()),
        };
        self.send_monitor_p_for(
            DistLocalMonitorRecipient::Process(watcher.clone()),
            wire_target,
            ref_,
        )
        .await
    }

    /// Send `DOP_MONITOR_P` whose local completion belongs to a channel alias.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the wire send fails.
    pub async fn send_channel_monitor_p(
        &mut self,
        wire_watcher: &DreamPid,
        target: &OffVmRemoteChannelTarget,
        ref_: DreamRef,
    ) -> Result<(), DistError> {
        let wire_target = match target {
            OffVmRemoteChannelTarget::Pid(pid) => MonitorTarget::Pid(pid.to_erly()),
            OffVmRemoteChannelTarget::Name { name, .. } => MonitorTarget::Name(name.clone()),
        };
        self.send_monitor_p_for(
            DistLocalMonitorRecipient::ChannelAlias {
                wire_watcher: wire_watcher.clone(),
            },
            wire_target,
            ref_,
        )
        .await
    }

    async fn send_monitor_p_for(
        &mut self,
        recipient: DistLocalMonitorRecipient,
        target: MonitorTarget,
        ref_: DreamRef,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_watcher = recipient.wire_watcher();
        let wire_ref = ref_.to_erly();
        self.dispatch_control(DistMessage::MonitorP {
            from: wire_watcher.clone(),
            to: target.clone(),
            ref_: wire_ref,
        })?;
        // Record after successful send so a send failure leaves no stale entry.
        match recipient {
            DistLocalMonitorRecipient::ChannelAlias { wire_watcher } => {
                self.local_monitors
                    .insert_channel_target(ref_, wire_watcher, target);
            }
            DistLocalMonitorRecipient::Process(watcher) => {
                self.local_monitors.insert_target(ref_, watcher, target);
            }
        }
        Ok(())
    }

    /// Bind an inbound registered-name monitor to the process selected when
    /// the scheduler applied the corresponding `MONITOR_P` event.
    ///
    /// Returns `false` when a same-window `DEMONITOR_P` already removed the
    /// reserved ref. In that case the scheduler-side monitor is cancelled by
    /// its ordered demonitor event and the connection entry must stay absent.
    pub fn bind_inbound_name_monitor(&mut self, ref_: &ErlRef, target: DreamPid) -> bool {
        self.dist_monitors.bind_named(ref_, target)
    }

    /// Send `DOP_DEMONITOR_P` to the peer and remove the local-origin entry.
    ///
    /// Called in two situations:
    ///
    /// 1. An explicit `erlang:demonitor/1,2` on a remote-pid monitor.
    /// 2. The local watcher exits: `exit_local_process` walks the watcher's
    ///    outstanding remote monitors and calls this for each, so the remote
    ///    target's `monitors_in` is cleaned up rather than holding a stale entry.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the wire send fails. The connection record is removed
    /// only after a successful send.
    pub async fn send_demonitor_p(
        &mut self,
        watcher: &DreamPid,
        target: &DreamPid,
        ref_: &DreamRef,
    ) -> Result<(), DistError> {
        self.send_demonitor_p_target(watcher, &DistMonitorTarget::Pid(target.clone()), ref_)
            .await
    }

    /// Send `DOP_DEMONITOR_P`, projecting the retained target role at the wire.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the wire send fails.
    pub async fn send_demonitor_p_target(
        &mut self,
        watcher: &DreamPid,
        target: &DistMonitorTarget,
        ref_: &DreamRef,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_watcher = watcher.to_erly();
        let wire_ref = ref_.to_erly();
        let wire_target = match target {
            DistMonitorTarget::Pid(pid) => MonitorTarget::Pid(pid.to_erly()),
            DistMonitorTarget::Name { name, .. } => MonitorTarget::Name(name.clone()),
        };
        self.dispatch_control(DistMessage::DemonitorP {
            from: wire_watcher,
            to: wire_target,
            ref_: wire_ref,
        })?;
        // Remove the connection-level record after a successful send.
        self.local_monitors.remove(ref_);
        Ok(())
    }

    /// Send an already wire-resolved `DOP_DEMONITOR_P`.
    ///
    /// The node coordinator uses this after it has atomically drained a local
    /// watcher's monitor entries. It deliberately does not mutate the monitor
    /// table a second time.
    #[doc(hidden)]
    pub async fn send_resolved_demonitor_p(
        &mut self,
        from: ErlPid,
        to: MonitorTarget,
        ref_: ErlRef,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        self.dispatch_control(DistMessage::DemonitorP { from, to, ref_ })
    }

    /// Roll back a channel-owned remote monitor by its completion reference.
    ///
    /// Unlike [`Self::send_demonitor_p`], this always retires the local
    /// connection record, including when writing `DOP_DEMONITOR_P` fails. A
    /// failed write means the connection can no longer be trusted to carry the
    /// rollback; keeping the local record would instead allow a late or
    /// connection-loss completion to target an alias the caller has cancelled.
    /// Returns `Ok(false)` without sending when the ref is absent or belongs to
    /// an ordinary process monitor.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the `DOP_DEMONITOR_P` wire send fails; the local channel-alias
    /// record is removed regardless of whether the send succeeded.
    pub async fn rollback_channel_monitor_p(&mut self, ref_: &DreamRef) -> Result<bool, DistError> {
        self.ensure_routable()?;
        let Some(entry) = self.local_monitors.entry(ref_).cloned() else {
            return Ok(false);
        };
        let DistLocalMonitorRecipient::ChannelAlias { wire_watcher } = entry.recipient else {
            return Ok(false);
        };
        let wire_ref = entry.ref_.to_erly();

        let result = self.dispatch_control(DistMessage::DemonitorP {
            from: wire_watcher.to_erly(),
            to: entry.wire_target,
            ref_: wire_ref,
        });
        let removed = self.local_monitors.remove_channel_entry(ref_);
        debug_assert!(removed.is_some(), "validated channel monitor disappeared");
        result.map(|()| true)
    }

    /// Send `DOP_LINK` to the peer and record the dist-side reverse link.
    ///
    /// Leg 1 of the outbound dist link path: when a local process (`local`)
    /// calls `erlang:link(RemotePid)`, DREAM sends `{DOP_LINK, Local, Remote}`
    /// so the peer registers the reverse link on its target process. The
    /// connection-level `dist_links` record `(local, remote)` drives the
    /// reverse `DOP_EXIT` (`notify_local_exit`) when the local linker later
    /// exits, and the `noconnection` EXIT fan-out (`links_on_nodedown_borrowed`) if the
    /// peer drops first. The BIF has already recorded the local link half
    /// (`Process.links`) so an inbound `DOP_EXIT` from the peer propagates.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the wire send fails.
    pub async fn send_link(
        &mut self,
        local: &DreamPid,
        remote: &DreamPid,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_remote = remote.to_erly();
        self.dispatch_control(DistMessage::Link {
            from: local.to_erly(),
            to: wire_remote.clone(),
        })?;
        // Record after a successful send so a send failure leaves no stale entry.
        self.dist_links.insert(local.clone(), wire_remote);
        Ok(())
    }

    /// Record a link confirmed by a successful distributed-spawn reply.
    ///
    /// The target node has already installed its half before sending the reply,
    /// so this is connection bookkeeping only: no second `DOP_LINK` is sent.
    pub fn bind_spawn_reply_link(&mut self, local: &DreamPid, remote: &DreamPid) {
        self.dist_links.insert(local.clone(), remote.to_erly());
    }

    /// Record a monitor confirmed by a successful distributed-spawn reply.
    ///
    /// The counterpart of [`Self::bind_spawn_reply_link`], and connection
    /// bookkeeping for the same reason: the target node installed its half
    /// before replying, so no `DOP_MONITOR_P` is sent. The entry exists so
    /// [`DistLocalMonitorTable::entries_on_nodedown_borrowed`] can resolve the monitor
    /// with `noconnection` when this connection dies -- the only thing that
    /// ever ends the watcher's wait, because the child died with its node.
    pub fn bind_spawn_reply_monitor(
        &mut self,
        ref_: DreamRef,
        watcher: DreamPid,
        child: &DreamPid,
    ) {
        self.local_monitors.insert(ref_, watcher, child.clone());
    }

    /// Consume a selected owned reason and reject one remote spawn link.
    ///
    /// Routing is validated before conversion. The connection link is removed
    /// only after the complete reason is an ETF value, so a conversion failure
    /// cannot partially mutate the connection relationship table.
    ///
    /// # Errors
    ///
    /// Returns routing, conversion, and transport errors before publication.
    #[doc(hidden)]
    pub async fn send_spawn_link_exit_owned(
        &mut self,
        requester: &DreamPid,
        child: &DreamPid,
        reason: OwnedTerm,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let reason = owned_to_etf(reason)?;
        let wire_child = child.to_erly();
        self.dist_links.remove(requester, &wire_child);
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        self.dispatch_control(exit_signal(
            exit_payload,
            requester.to_erly(),
            wire_child,
            reason,
            None,
        ))
    }

    /// Consume a selected owned reason into one outbound `DOP_EXIT2`.
    ///
    /// # Errors
    ///
    /// Returns a routing, owned-projection, unsupported-wire-shape, or
    /// transport error before reporting delivery.
    #[doc(hidden)]
    pub async fn send_exit2_owned(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
        reason: OwnedTerm,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let reason_etf = owned_to_etf(reason)?;
        self.send_exit2_preencoded(from, to, reason_etf, None).await
    }

    /// Queue a canonical group-leader control on this exact peer connection.
    ///
    /// The leader and target are identity handles; this operation needs no
    /// detached term conversion. Connection quarantine, frame admission, and
    /// output accounting share the ordinary control-message transaction.
    #[doc(hidden)]
    pub fn send_group_leader(
        &mut self,
        requester: &DreamPid,
        leader: &DreamPid,
        target: &DreamPid,
    ) -> Result<(), GroupLeaderControlFailure> {
        self.ensure_routable()
            .map_err(GroupLeaderControlFailure::BeforeEnqueue)?;
        self.out_queue
            .reserve_prepared_frame_notifications(Some(requester))
            .map_err(|_| GroupLeaderControlFailure::NotificationStorage)?;
        let pending_before = self.conn.pending_write_bytes();
        self.conn
            .enqueue(DistMessage::GroupLeader {
                from: leader.to_erly(),
                to: target.to_erly(),
            })
            .map_err(GroupLeaderControlFailure::BeforeEnqueue)?;
        let queued = self
            .conn
            .pending_write_bytes()
            .saturating_sub(pending_before) as u64;
        self.out_queue
            .note_group_leader_control_queued(requester, queued);
        self.conn
            .try_flush()
            .map_err(GroupLeaderControlFailure::Installed)?;
        self.out_queue
            .reconcile_flushed(self.conn.pending_write_bytes() as u64);
        Ok(())
    }

    /// Publish one already encoded selected `DOP_EXIT2` control operation.
    ///
    /// The node coordinator uses this after converting the reason and optional
    /// sequential token as one source-owned preparation. No term traversal or
    /// source ownership remains at this destination terminal.
    #[doc(hidden)]
    pub async fn send_exit2_preencoded(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
        reason: EtfTerm,
        trace_token: Option<EtfTerm>,
    ) -> Result<(), DistError> {
        self.send_exit2_preencoded_priority(from, to, reason, trace_token, false)
            .await
    }

    /// Preserve requested priority in the exact peer's alternative-action PID exit.
    /// Fall back to ordinary EXIT2 when the peer does not support that opcode.
    #[doc(hidden)]
    pub async fn send_exit2_preencoded_priority(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
        reason: EtfTerm,
        trace_token: Option<EtfTerm>,
        priority: bool,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_from = from.to_erly();
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        let control = if priority && self.negotiated_flags.contains(DFlag::AltactSig) {
            DistMessage::AltactSigSend {
                from: wire_from,
                to: AltactTarget::Pid(to.to_erly()),
                is_exit: true,
                prio: true,
                payload: reason,
                trace_token,
            }
        } else {
            choose_exit2_signal(exit_payload, wire_from, to.to_erly(), reason, trace_token)
        };
        self.dispatch_control(control)?;
        Ok(())
    }

    /// Consume a selected owned reason into one alias-targeted exit signal.
    ///
    /// A peer without alternative-action support returns `false` and retires
    /// the owner without conversion because no wire operation will be sent.
    ///
    /// # Errors
    ///
    /// Returns a routing, owned-projection, unsupported-wire-shape, or
    /// transport error before reporting delivery.
    #[doc(hidden)]
    pub async fn send_exit2_alias_owned(
        &mut self,
        from: &DreamPid,
        alias: &DreamRef,
        reason: OwnedTerm,
        priority: bool,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        if !self.negotiated_flags.contains(DFlag::AltactSig) {
            return Ok(false);
        }
        let reason_etf = owned_to_etf(reason)?;
        self.send_exit2_alias_preencoded(from, alias, reason_etf, None, priority)
            .await
    }

    /// Whether this exact routed peer admits an alternative-action exit.
    #[doc(hidden)]
    pub fn admits_selected_alias_exit(&self) -> Result<bool, DistError> {
        self.ensure_routable()?;
        Ok(self.negotiated_flags.contains(DFlag::AltactSig))
    }

    /// Publish one already encoded selected alias exit and optional token.
    #[doc(hidden)]
    pub async fn send_exit2_alias_preencoded(
        &mut self,
        from: &DreamPid,
        alias: &DreamRef,
        reason: EtfTerm,
        trace_token: Option<EtfTerm>,
        priority: bool,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        if !self.negotiated_flags.contains(DFlag::AltactSig) {
            return Ok(false);
        }
        let wire_from = from.to_erly();
        self.dispatch_control(DistMessage::AltactSigSend {
            from: wire_from,
            to: AltactTarget::Alias(alias.to_erly()),
            is_exit: true,
            prio: priority,
            payload: reason,
            trace_token,
        })?;
        Ok(true)
    }

    /// Send `DOP_UNLINK_ID` to the peer and remove the dist-side link entry.
    ///
    /// The OTP-23.1+ async unlink protocol: `{DOP_UNLINK_ID, Id, Local,
    /// Remote}`. The peer replies `DOP_UNLINK_ID_ACK`, which the initiator's
    /// `Signal::UnlinkAck` drain uses to clear the local link half (keyed on
    /// `id`). Removing the `(local, remote)` pair from `dist_links` here stops
    /// the local linker's later exit from sending a now-stale reverse
    /// `DOP_EXIT` to a peer it has unlinked from.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the wire send fails. The connection record is removed
    /// only after a successful send.
    pub async fn send_unlink(
        &mut self,
        id: u64,
        local: &DreamPid,
        remote: &DreamPid,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_remote = remote.to_erly();
        self.dispatch_control(DistMessage::UnlinkId {
            id,
            from: local.to_erly(),
            to: wire_remote.clone(),
        })?;
        // Remove the connection-level record after a successful send.
        self.dist_links.remove(local, &wire_remote);
        Ok(())
    }

    /// Reply `noproc` to one inbound link that never became established.
    ///
    /// The exact connection-table pair is removed before the write so the
    /// ordinary local-exit fanout cannot later send the process's actual exit
    /// reason for the same queued operation. A failed write is resolved by
    /// connection teardown rather than by reviving the retired relationship.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the wire send fails. Returns `Ok(false)` without sending when
    /// `(local, remote)` names no queued link (already resolved or never
    /// queued).
    ///
    /// # Panics
    ///
    /// Never in practice: the `expect("noproc is a valid atom")` on
    /// `Atom::from_utf8(b"noproc")` only fires if that literal is not valid
    /// UTF-8, which it always is.
    pub async fn send_queued_link_noproc(
        &mut self,
        local: &DreamPid,
        remote: &DreamPid,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        let noproc = EtfTerm::Atom(
            erly_symbols::Atom::from_utf8(b"noproc").expect("noproc is a valid atom"),
        );
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        let wire_remote = remote.to_erly();
        let Some(message) = self
            .dist_links
            .take_exit(local, &wire_remote, noproc, exit_payload)
        else {
            return Ok(false);
        };
        self.dispatch_control(message)?;
        Ok(true)
    }

    /// Reply `noproc` to one inbound monitor that never became established.
    ///
    /// The monitor table supplies the original watched pid or registered name
    /// and the remote watcher. Removing the ref before transport keeps the
    /// later actual-reason fanout from observing the queued monitor.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// returns `DistError::Connection` (plaintext) or `DistError::Tls` (TLS)
    /// if the wire send fails. Returns `Ok(false)` without sending when
    /// `ref_` names no queued monitor (already resolved or never queued).
    ///
    /// # Panics
    ///
    /// Never in practice: the `expect("noproc is a valid atom")` on
    /// `Atom::from_utf8(b"noproc")` only fires if that literal is not valid
    /// UTF-8, which it always is.
    pub async fn send_queued_monitor_noproc(&mut self, ref_: &DreamRef) -> Result<bool, DistError> {
        self.ensure_routable()?;
        let noproc = EtfTerm::Atom(
            erly_symbols::Atom::from_utf8(b"noproc").expect("noproc is a valid atom"),
        );
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        let wire_ref = ref_.to_erly();
        let Some(message) = self
            .dist_monitors
            .take_down(&wire_ref, noproc, exit_payload)
        else {
            return Ok(false);
        };
        self.dispatch_control(message)?;
        Ok(true)
    }

    /// Reply to an inbound `DOP_MONITOR_P` whose target pid is absent.
    ///
    /// Sends `DOP_MONITOR_P_EXIT reason=noproc` back to the remote watcher and
    /// removes the connection-level `dist_monitors` entry that
    /// `route_events_to_inbox` inserted optimistically: connection-level
    /// recording happens before the scheduler checks pid liveness.
    ///
    /// # Wire shape
    ///
    /// `{DOP_MONITOR_P_EXIT, Watched, watcher, ref, noproc}`:
    /// `from = Watched`, `to = watcher` (the remote pid that sent the original
    /// `MONITOR_P`). `watched` retains whether the original target was a pid or
    /// registered name; no placeholder pid is manufactured for the name case.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the wire send fails; the caller folds a transport
    /// error into a peer close exactly as it would for any other send.
    ///
    /// # Panics
    ///
    /// Never in practice: the `expect("noproc is a valid atom")` on
    /// `Atom::from_utf8(b"noproc")` only fires if that literal is not valid
    /// UTF-8, which it always is.
    pub async fn send_monitor_p_exit_noproc(
        &mut self,
        watched: &DistMonitorTarget,
        watcher: &DreamPid,
        ref_: &DreamRef,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let noproc = erly_etf::Term::Atom(
            erly_symbols::Atom::from_utf8(b"noproc").expect("noproc is a valid atom"),
        );
        let watched = match watched {
            DistMonitorTarget::Pid(pid) => MonitorTarget::Pid(pid.to_erly()),
            DistMonitorTarget::Name { name, .. } => MonitorTarget::Name(name.clone()),
        };
        // `erts_dsig_send_m_exit` is `DFLAG_EXIT_PAYLOAD`-conditional
        // (`dist.c:1510`), so this immediate noproc reply picks the
        // `DOP_PAYLOAD_MONITOR_P_EXIT` vs legacy variant like every other
        // monitor-death sender.
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        let wire_ref = ref_.to_erly();
        let msg = monitor_exit_signal(
            exit_payload,
            watched,
            watcher.to_erly(),
            wire_ref.clone(),
            noproc,
        );
        self.dispatch_control(msg)?;
        // Remove the dist_monitors entry the inbox path inserted optimistically;
        // the monitor can never fire now that noproc was replied.
        self.dist_monitors.remove(&wire_ref);
        Ok(())
    }

    /// Emit an outbound CONTROL frame through the accumulating producer.
    ///
    /// The transport control producer:
    /// `enqueue` the frame WITHOUT flushing, feed its wire size into the
    /// `+zdbbl` watermark, then do a single NON-BLOCKING `try_flush` and
    /// reconcile the counter to the real pending bytes. A fast peer drains the
    /// frame in that one `try_flush`; a slow one leaves it queued.
    ///
    /// The alternative -- `conn.send`, which is `write_all` on the socket --
    /// awaits until every byte lands, and erly documents exactly that: "a slow
    /// peer stalls the sending task". The node coordinator awaits these flushes
    /// serially on the task that also drives the scheduler
    /// (`DreamNode::drive_scheduler_once`), so a peer that connects and then
    /// stops reading stopped every BEAM process on this node rather than only
    /// the signal's originator.
    ///
    /// No sender is parked. A control signal has no BEAM process to suspend --
    /// an exit signal's originator is typically already dead -- which is OTP's
    /// `no_suspend` control path: `dsig_send_ctl` sets `ctx->reds = 1` and
    /// asserts the send never returns `ERTS_DSIG_SEND_CONTINUE`, so the signal
    /// is enqueued on `dep->out_queue` regardless of `ERTS_DE_QFLG_BUSY`
    /// (`erts/emulator/beam/dist.c`, OTP 29.0.5). The bytes still count toward
    /// the watermark, so control traffic contributes to the busy edge that
    /// parks ordinary senders, exactly as `qsize` does in OTP.
    ///
    /// Routability is NOT gated here: each caller keeps whichever
    /// `ensure_routable` contract it already had, so an inbound-routing
    /// optimistic ack still writes on a quarantined dial.
    ///
    /// # Errors
    ///
    /// Returns `Err` if encoding the frame fails, the transport's pending-write
    /// cap is exceeded, or the non-blocking flush hits a dead socket.
    fn dispatch_control(&mut self, dist_msg: DistMessage) -> Result<(), DistError> {
        let pending_before = self.conn.pending_write_bytes();
        self.conn.enqueue(dist_msg)?;
        let queued_len = self
            .conn
            .pending_write_bytes()
            .saturating_sub(pending_before) as u64;
        self.out_queue.note_frame_queued(None, queued_len);

        self.conn.try_flush()?;
        self.out_queue
            .reconcile_flushed(self.conn.pending_write_bytes() as u64);
        Ok(())
    }

    /// Drive the reverse distribution signals to this peer on local process exit.
    ///
    /// Walks this connection's link/monitor tables for entries referencing
    /// `local_pid`, flushes a `DOP_EXIT` per link and a `DOP_MONITOR_P_EXIT` per
    /// monitor (carrying the already-ETF-encoded `reason`), then drops the
    /// matching entries. The per-peer half of `DreamNode::exit_local_process`.
    ///
    /// `trace_token` is the dying process's active sequential-trace token as
    /// the wire 5-tuple, already serial-bumped by the exit path. It rides the
    /// link-death fan-out only, promoting those frames to `DOP_EXIT_TT` (13) /
    /// `DOP_PAYLOAD_EXIT_TT` (25); the monitor-death fan-out stays tokenless
    /// because `erts_dsig_send_m_exit` (`dist.c:1498`) has no token parameter
    /// and no `_TT` monitor-exit opcode exists.
    ///
    /// # Errors
    ///
    /// Returns `Err` if any of the reverse-exit wire sends fails. The first
    /// transport error short-circuits the remaining flushes; the caller folds
    /// it into a peer close.
    pub async fn notify_local_exit(
        &mut self,
        local_pid: &DreamPid,
        reason: &EtfTerm,
        trace_token: Option<&EtfTerm>,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        let exits = self
            .dist_links
            .links_to_notify(local_pid, reason, exit_payload, trace_token);
        let downs = self
            .dist_monitors
            .monitors_to_notify(local_pid, reason, exit_payload);

        for msg in exits.into_iter().chain(downs) {
            self.dispatch_control(msg)?;
        }

        self.dist_links.remove_local(local_pid);
        self.dist_monitors.remove_local(local_pid);
        Ok(())
    }
}

/// Build the outbound `exit/2` control message, selecting the
/// `DFLAG_EXIT_PAYLOAD` wire variant.
///
/// Pure decision seam for the selected outbound exit path so the OTP encode
/// choice is unit-testable without a live transport. When `exit_payload` is set the message is the
/// `DOP_PAYLOAD_EXIT2` variant (op 26, reason carried as a separate payload);
/// otherwise the legacy `DOP_EXIT2` (op 8, reason inlined). The `erly-erldist`
/// encoder assigns a fixed opcode per variant, so the sender picks it.
fn choose_exit2_signal(
    exit_payload: bool,
    from: ErlPid,
    to: ErlPid,
    reason: EtfTerm,
    trace_token: Option<EtfTerm>,
) -> DistMessage {
    if exit_payload {
        DistMessage::PayloadExit2 {
            from,
            to,
            reason,
            trace_token,
        }
    } else {
        DistMessage::Exit2 {
            from,
            to,
            reason,
            trace_token,
        }
    }
}

/// Late binding for the authentication cookie selected for a peer.
///
/// OTP's distribution driver asks `auth:get_cookie(Node)` immediately before every
/// handshake, so `erlang:set_cookie/{1,2}` takes effect on the *next*
/// connection without restarting distribution. A [`DistClient`] on its own
/// knows only the cookie it was constructed with; installing a resolver with
/// [`DistClient::with_cookie_resolver`] gives it the same late binding.
/// [`DistServer::with_cookie_resolver`](crate::server::DistServer::with_cookie_resolver)
/// resolves inbound cookies after the final peer name is known.
///
/// Returning `None` means "no opinion" and falls back to the construction
/// cookie, which is what a node whose cookie was never changed programmatically
/// always does.
pub trait DistCookieResolver: Send + Sync {
    /// The cookie to authenticate with for `peer_node`, or `None` to use the
    /// client or listener's construction cookie.
    fn cookie_for(&self, peer_node: &NodeName) -> Option<String>;
}

/// DREAM's outbound Erlang distribution client.
///
/// Manages outbound connections to BEAM peers, routes incoming control
/// messages into the local process model, and encodes outbound SEND messages.
///
/// # Usage
///
/// ```rust,no_run
/// use dreamvm_distribution::client::DistClient;
/// use erly_symbols::NodeName;
///
/// # async fn example() {
/// let client = DistClient::new(
///     "dream@localhost",
///     "secretcookie",
/// ).expect("valid node name");
///
/// // Connect to a peer BEAM node.
/// let peer = NodeName::parse("peer@localhost").unwrap();
/// let _peer = client.connect_peer(&peer).await.unwrap();
/// # }
/// ```
pub struct DistClient {
    /// Local node identity used in the handshake.
    identity: HandshakeIdentity,
    /// The shared cookie for authentication, used whenever no
    /// [`cookie_resolver`](Self::with_cookie_resolver) is installed or the
    /// installed one has no opinion about the peer.
    cookie: String,
    /// Optional late binding for the outgoing cookie; see
    /// [`DistCookieResolver`].
    cookie_resolver: Option<Arc<dyn DistCookieResolver>>,
    /// EPMD daemon address (default: 127.0.0.1:4369).
    epmd_addr: SocketAddr,
    /// How long a peer may remain silent before the connection times out.
    net_ticktime: std::time::Duration,
    /// TLS material for node-to-node distribution. `None` selects plaintext;
    /// `Some` dials peers over TLS with mutual-TLS node
    /// auth, the `-proto_dist inet_tls` equivalent. Set via
    /// [`DistClient::with_tls`].
    tls: Option<DistTlsConfig>,
    /// The `+zdbbl` distribution buffer busy limit (bytes) stamped onto every
    /// [`PeerConnection`] this client dials. Sourced from the runtime
    /// `Environment::dist_buf_busy_limit`; default 1 MiB
    /// ([`DEFAULT_DIST_BUF_BUSY_LIMIT`]).
    dist_buf_busy_limit: u64,
    /// VM-owned wire-byte counters captured by every connection.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl DistClient {
    /// Construct a new `DistClient`.
    ///
    /// `local_node` is the full node name (`name@host`); `cookie` is the shared
    /// secret for dist authentication.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-dial syntax failure; no connection was attempted.
    pub fn new(local_node: &str, cookie: &str) -> Result<Self, DistError> {
        Self::with_epmd(local_node, cookie, SocketAddr::from(([127, 0, 0, 1], 4369)))
    }

    /// Construct a `DistClient` with a custom EPMD address.
    ///
    /// Useful in tests where EPMD runs on a non-standard port.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-dial syntax failure; no connection was attempted.
    pub fn with_epmd(
        local_node: &str,
        cookie: &str,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let node_name = NodeName::parse(local_node).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: local_node.to_string(),
            })
        })?;

        let identity = HandshakeIdentity::new(
            node_name,
            1, // Placeholder for client-only mode; a registered node uses EPMD's creation.
            HandshakeRole::Initiator,
            default_dflags(false),
        );

        Ok(Self {
            identity,
            cookie: cookie.to_owned(),
            cookie_resolver: None,
            epmd_addr,
            net_ticktime: std::time::Duration::from_secs(60),
            tls: None,
            dist_buf_busy_limit: crate::dist_out_queue::DEFAULT_DIST_BUF_BUSY_LIMIT,
            io_accounting: Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        })
    }

    /// Construct a hidden client whose node name is assigned by its first peer.
    ///
    /// OTP uses this mode for `erl -remsh Node` when the caller did not provide
    /// `-name` or `-sname`: the initiator sends `undefined@HOST` with
    /// `DFLAG_NAME_ME`, does not listen or register with EPMD, and adopts the
    /// name and creation returned by the remote node. `host` is the local short
    /// hostname used in that host-only handshake identity.
    ///
    /// A bare client cannot publish a VM-wide identity safely. Its ordinary
    /// connect methods therefore reject dynamic mode before network I/O.
    /// The `dreamvm-node` coordinator owns the identity-incarnation token and
    /// the commit-before-routing sequence.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered`) if the synthesised
    /// `undefined@host` local node name is not syntactically valid (only
    /// possible if `host` itself contains characters `NodeName::parse`
    /// rejects, e.g. an embedded `@`).
    pub fn dynamic(host: &str, cookie: &str) -> Result<Self, DistError> {
        Self::dynamic_with_epmd(host, cookie, SocketAddr::from(([127, 0, 0, 1], 4369)))
    }

    /// Construct a dynamic-name client with a custom EPMD address.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered`) if the synthesised
    /// `undefined@host` local node name is not syntactically valid (only
    /// possible if `host` itself contains characters `NodeName::parse`
    /// rejects, e.g. an embedded `@`); propagated from the internal
    /// [`Self::with_epmd`] call.
    ///
    /// # Panics
    ///
    /// Never in practice: the `expect("with_epmd already validated the
    /// dynamic name")` re-parses the exact same `local_node` string that
    /// [`Self::with_epmd`] just parsed successfully two lines above (the
    /// call this function makes returns `Err` and short-circuits via `?`
    /// otherwise), and `NodeName::parse` is a pure function of its input, so
    /// the second parse cannot fail when the first one did not.
    pub fn dynamic_with_epmd(
        host: &str,
        cookie: &str,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let local_node = format!("undefined@{host}");
        let mut client = Self::with_epmd(&local_node, cookie, epmd_addr)?;
        client.identity = HandshakeIdentity::new(
            NodeName::parse(&local_node).expect("with_epmd already validated the dynamic name"),
            0,
            HandshakeRole::Initiator,
            default_dflags(false).set(DFlag::NameMe),
        );
        Ok(client)
    }

    /// Resolve the outgoing cookie per peer at dial time instead of pinning the
    /// construction cookie for the client's lifetime.
    ///
    /// This is what makes `erlang:set_cookie/{1,2}` observable on the wire: the
    /// node installs a resolver backed by its cookie store, and every
    /// subsequent handshake authenticates with the cookie currently configured
    /// for that peer. Without it, the cookie captured when distribution started
    /// is the only one the node can ever present.
    #[must_use]
    pub fn with_cookie_resolver(mut self, resolver: Arc<dyn DistCookieResolver>) -> Self {
        self.cookie_resolver = Some(resolver);
        self
    }

    /// The cookie to present to `peer_node`: the resolver's answer when one is
    /// installed and has an opinion, else the construction cookie.
    fn cookie_for(&self, peer_node: &NodeName) -> std::borrow::Cow<'_, str> {
        match self
            .cookie_resolver
            .as_ref()
            .and_then(|resolver| resolver.cookie_for(peer_node))
        {
            Some(cookie) => std::borrow::Cow::Owned(cookie),
            None => std::borrow::Cow::Borrowed(self.cookie.as_str()),
        }
    }

    /// Use the supplied VM-owned socket-wire accounting handle.
    #[must_use]
    pub fn with_io_accounting(
        mut self,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        self.io_accounting = io_accounting;
        self
    }

    /// Set the net tick time used by future outbound connections.
    ///
    /// The transport validates the duration when a connection is opened.
    #[must_use]
    pub fn with_net_ticktime(mut self, net_ticktime: std::time::Duration) -> Self {
        self.net_ticktime = net_ticktime;
        self
    }

    /// Set the `+zdbbl` distribution buffer busy limit (bytes) for connections
    /// this client dials from now on.
    pub fn set_dist_buf_busy_limit(&mut self, limit: u64) {
        self.dist_buf_busy_limit = limit;
    }

    /// Enable TLS for outbound distribution connections.
    ///
    /// After this, [`connect_peer`](Self::connect_peer)
    /// dials the peer over a TLS-wrapped socket (mutual-TLS node auth per the
    /// `DistTlsConfig` posture) instead of plaintext TCP. The transport selector
    /// is config-driven: a node configured with dist-TLS material calls this on
    /// its dialer so it dials out over TLS, paralleling the acceptor side
    /// (`DistServer::with_tls`). Builder-style; returns `self`.
    ///
    /// This mirrors OTP's `-proto_dist inet_tls`, which selects the TLS
    /// distribution module for both the listen and connect directions: the
    /// choice is node-wide, not per-peer.
    pub fn with_tls(mut self, tls: DistTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Set whether outbound handshakes advertise `DFLAG_PUBLISHED`.
    ///
    /// A *visible* node advertises Published on both its acceptor and its
    /// initiator handshakes; the negotiated flag (the AND of both peers' bits) is
    /// what `nodes/0` keys on. The node coordinator calls this so its outbound
    /// dialer matches the node's configured visibility: otherwise a visible
    /// DREAM node would still dial out as hidden, and `nodes/0` would omit peers
    /// it dialed even when both sides are visible.
    ///
    /// A node's publish status is fixed for the node and applied to every
    /// handshake it runs, initiator or acceptor.
    pub fn set_visibility(&mut self, published: bool) {
        let node_name = self.identity.node_name.clone();
        let creation = self.identity.creation();
        self.identity = HandshakeIdentity::new(
            node_name,
            creation,
            HandshakeRole::Initiator,
            default_dflags(published),
        );
    }

    /// Update the local node creation advertised by future handshakes.
    ///
    /// The dialer is constructed with a placeholder creation (`1`) before the
    /// node registers with EPMD. Call this after `DreamNode::listen` obtains
    /// the EPMD-assigned creation (`DistListenerHandle::creation`) so that
    /// every `PeerConnection` produced by subsequent `connect_peer` calls
    /// advertises the correct incarnation counter.
    ///
    /// This also updates the advertised creation in the initiator handshake so
    /// the remote peer sees the correct incarnation counter in the DIST header.
    pub fn set_creation(&mut self, creation: u32) {
        let node_name = self.identity.node_name.clone();
        let published = self.identity.dflags.contains(DFlag::Published);
        self.identity = HandshakeIdentity::new(
            node_name,
            creation,
            HandshakeRole::Initiator,
            default_dflags(published),
        );
    }

    /// Adopt the identity a peer assigned during a dynamic-name handshake.
    ///
    /// The first `DFLAG_NAME_ME` connection names the local node. Later dials
    /// use that stable assigned identity instead of asking every peer for a new
    /// one. Node coordinators call this immediately after the naming handshake.
    #[doc(hidden)]
    pub fn adopt_dynamic_identity(&mut self, node_name: NodeName, creation: u32) {
        debug_assert!(self.identity.dflags.contains(DFlag::NameMe));
        self.identity = HandshakeIdentity::new(
            node_name,
            creation,
            HandshakeRole::Initiator,
            default_dflags(false),
        );
    }

    /// Whether this client is waiting for a peer to assign its local name.
    #[doc(hidden)]
    pub fn requests_dynamic_name(&self) -> bool {
        self.identity.dflags.contains(DFlag::NameMe)
    }

    fn dynamic_name_admission(
        &self,
    ) -> (
        Option<DynamicNameAdmission>,
        Option<PendingLocalIdentityReservation>,
    ) {
        if !self.requests_dynamic_name() {
            return (None, None);
        }

        let slot = Arc::new(Mutex::new(None));
        let callback_slot = Arc::clone(&slot);
        let admission: DynamicNameAdmission = Arc::new(move |node, creation| {
            if creation < 4 {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("dynamic node identity {node}/{creation} uses a reserved creation"),
                )));
            }
            let reservation = NodeIdentityReservation::exact(node.clone(), creation)
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?;
            let mut pending = callback_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pending.is_some() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the dynamic handshake proposed more than one local identity",
                )));
            }
            *pending = Some(reservation);
            Ok(())
        });
        (Some(admission), Some(slot))
    }

    fn assemble_connected_peer(
        &self,
        conn: DistTransport,
        pending: Option<PendingLocalIdentityReservation>,
    ) -> Result<PeerConnection, DistError> {
        let peer_creation = conn.peer_creation();
        let negotiated_flags = conn.negotiated_flags();
        // A NameMe initiator enters with `undefined@host` / creation 0 and
        // adopts both values from the peer's `named:` challenge response. The
        // handshaked transport is therefore authoritative even for the static
        // case (where it equals `self.identity`).
        let local_creation = conn.local_creation();
        let local_node = conn.local_node_name().as_str().parse().ok();
        let reservation = pending.and_then(|slot| {
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        });
        if self.requests_dynamic_name() && reservation.is_none() {
            return Err(DistError::DynamicNameAdmissionMissing);
        }

        // A NameMe connection must not synthesize an external local dist port
        // before its retained reservation is committed. External construction
        // acquires the exact node/creation pair in the process-wide registry,
        // which would make the pending reservation lose its commit authority.
        let dist_port_node = if reservation.is_some() {
            None
        } else {
            local_node
        };

        Ok(PeerConnection::assemble(
            conn,
            peer_creation,
            local_creation,
            dist_port_node,
            negotiated_flags,
            self.dist_buf_busy_limit,
        )
        .with_pending_local_activation(reservation))
    }

    /// Dial the named remote node and return the established connection.
    ///
    /// Performs the EPMD `port_please` lookup and the initiator handshake. The
    /// node coordinator folds the returned peer into its unified multi-peer pool
    /// alongside inbound-accepted peers, so a single pool holds both directions.
    ///
    /// When TLS is configured ([`with_tls`](Self::with_tls)) the dial runs over
    /// a TLS-wrapped socket (mutual-TLS node auth); otherwise plaintext TCP. The
    /// returned [`PeerConnection`] is transport-blind: the coordinator drives a
    /// TLS peer and a plaintext peer identically.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the EPMD lookup, TCP (or TLS) connect, or distribution
    /// handshake fails. A cookie mismatch surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`; a TLS-side
    /// rejection (no peer cert, wrong CA, failed CN/SAN pin) surfaces as
    /// `DistError::Tls(..)`. A dynamic client returns
    /// [`DistError::DynamicNameAdoptionOwnerRequired`] before network I/O;
    /// use the VM-owning `DreamNode` coordinator for NameMe.
    pub async fn connect_peer(&self, peer_node: &NodeName) -> Result<PeerConnection, DistError> {
        if self.requests_dynamic_name() {
            return Err(DistError::DynamicNameAdoptionOwnerRequired);
        }
        self.connect_peer_inner(peer_node).await
    }

    /// Dial a peer while one VM coordinator owns dynamic-name adoption.
    ///
    /// The caller has already reserved an incarnation owner. The returned
    /// connection remains quarantined until
    /// [`PeerConnection::activate_pending_local_identity`] commits its retained
    /// exact identity with that owner; every routing primitive fails before
    /// that atomic activation.
    #[doc(hidden)]
    pub async fn connect_peer_for_adoption(
        &self,
        peer_node: &NodeName,
        _owner: &VmIdentityIncarnationToken,
    ) -> Result<PeerConnection, DistError> {
        self.connect_peer_inner(peer_node).await
    }

    async fn connect_peer_inner(&self, peer_node: &NodeName) -> Result<PeerConnection, DistError> {
        let (dynamic_name_admission, pending) = self.dynamic_name_admission();
        let cookie = self.cookie_for(peer_node);
        let conn: DistTransport = match &self.tls {
            None => {
                let options = ConnectOptions {
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    dynamic_name_admission: dynamic_name_admission.clone(),
                    ..ConnectOptions::default()
                };
                DistTransport::plain(
                    connect(&self.identity, peer_node, &cookie, &options).await?,
                    Arc::clone(&self.io_accounting),
                )
            }
            Some(tls) => {
                let options = TlsConnectOptions {
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tls: tls.build_client()?,
                    dynamic_name_admission: dynamic_name_admission.clone(),
                    ..TlsConnectOptions::default()
                };
                DistTransport::tls(
                    tls_connect(&self.identity, peer_node, &cookie, &options).await?,
                    Arc::clone(&self.io_accounting),
                )
            }
        };

        self.assemble_connected_peer(conn, pending)
    }

    /// Dial a remote node by connecting directly to a known address, bypassing EPMD.
    ///
    /// Like [`connect_peer`](Self::connect_peer) but skips the EPMD `port_please`
    /// lookup and connects directly to `peer_addr`. Used in `ERL_DIST_PORT` mode,
    /// where every node in the cluster listens on a fixed port: the caller
    /// constructs `peer_addr` as `peer_host:ERL_DIST_PORT` and dials directly.
    ///
    /// `ERL_DIST_PORT` is a DREAM extension, not an OTP env var (OTP 29 has
    /// none). OTP's own no-EPMD setup path runs a custom `-epmd_module` whose
    /// `address_please/3` (and, if it does not short-circuit the port,
    /// `port_please/2,3`) resolve the peer address from a convention instead of
    /// contacting EPMD. Dialing a precomputed `peer_host:port` directly is the
    /// Rust-native equivalent.
    ///
    /// # Errors
    ///
    /// Returns `Err` for the same handshake and transport failure modes as
    /// [`connect_peer`](Self::connect_peer), except EPMD is not consulted.
    /// Dynamic clients return
    /// [`DistError::DynamicNameAdoptionOwnerRequired`] before opening the
    /// supplied address.
    pub async fn connect_peer_at(
        &self,
        peer_node: &NodeName,
        peer_addr: SocketAddr,
    ) -> Result<PeerConnection, DistError> {
        if self.requests_dynamic_name() {
            return Err(DistError::DynamicNameAdoptionOwnerRequired);
        }
        self.connect_peer_at_inner(peer_node, peer_addr).await
    }

    /// Dial a direct address while one VM coordinator owns NameMe adoption.
    ///
    /// The returned connection is quarantined until its retained exact
    /// identity is atomically activated; see
    /// [`PeerConnection::activate_pending_local_identity`].
    #[doc(hidden)]
    pub async fn connect_peer_at_for_adoption(
        &self,
        peer_node: &NodeName,
        peer_addr: SocketAddr,
        _owner: &VmIdentityIncarnationToken,
    ) -> Result<PeerConnection, DistError> {
        self.connect_peer_at_inner(peer_node, peer_addr).await
    }

    async fn connect_peer_at_inner(
        &self,
        peer_node: &NodeName,
        peer_addr: SocketAddr,
    ) -> Result<PeerConnection, DistError> {
        let (dynamic_name_admission, pending) = self.dynamic_name_admission();
        let cookie = self.cookie_for(peer_node);
        let options_no_epmd = ConnectOptions {
            epmd_address: self.epmd_addr,
            net_ticktime: self.net_ticktime,
            dynamic_name_admission: dynamic_name_admission.clone(),
            ..ConnectOptions::default()
        };

        let conn: DistTransport = match &self.tls {
            None => DistTransport::plain(
                connect_at(
                    peer_addr,
                    &self.identity,
                    peer_node,
                    &cookie,
                    &options_no_epmd,
                )
                .await?,
                Arc::clone(&self.io_accounting),
            ),
            Some(tls) => {
                let tls_options = TlsConnectOptions {
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tls: tls.build_client()?,
                    dynamic_name_admission: dynamic_name_admission.clone(),
                    ..TlsConnectOptions::default()
                };
                DistTransport::tls(
                    tls_connect_at(peer_addr, &self.identity, peer_node, &cookie, &tls_options)
                        .await
                        .map_err(DistError::from)?,
                    Arc::clone(&self.io_accounting),
                )
            }
        };

        self.assemble_connected_peer(conn, pending)
    }

    /// The local node's name.
    pub fn local_node_name(&self) -> &NodeName {
        &self.identity.node_name
    }

    /// The local creation advertised by this client.
    pub fn local_creation(&self) -> u32 {
        self.identity.creation()
    }
}

#[cfg(test)]
mod tests;
