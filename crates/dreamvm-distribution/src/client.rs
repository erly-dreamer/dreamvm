//! Outbound Erlang distribution connections.
//!
//! [`DistClient`] resolves peers through EPMD or a supplied socket address,
//! performs the initiator side of the distribution handshake, and exposes the
//! established [`PeerConnection`] used to send and receive control messages.
//! The caller may use the client's simple stored-connection API or place
//! returned peers in the unified pool owned by `dreamvm-node`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ProcessTable;
use dreamvm_process::{
    DistMonitorTarget, DistSpawnLinkOutcome, DistSpawnReplyAction, OffVmRemoteChannelTarget,
};
// `DreamDistEvent` = the DREAM-internal event type from `dreamvm-resources`.
// `DistEvent` from `erly_erldist_tokio` is the wire-level event (Message / Closed / Tick).
use dreamvm_resources::{
    DistEvent as DreamDistEvent, DistInbox, DistInboxNodeDownCause, DistInboxSender,
    DistMonitorObject, DistMonitorRecipient,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::{
    ExternalNodeLease, NodeIdentityReservation, Pid as DreamPid, Ref as DreamRef,
    VmIdentityDomain, VmIdentityIncarnationToken, VmIdentityLifecycleError, VmWireIdentity,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use erly_erldist::AltactTarget;
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::router::apply_events_to_table;
use crate::router::{collect_dist_events_for_recipient, validate_peer_bound_control_source};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::term_conv::dream_to_etf;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::term_conv::owned_to_etf;
use crate::tls_config::DistTlsConfig;
use crate::transport::DistTransport;

type PendingLocalIdentityReservation = Arc<Mutex<Option<NodeIdentityReservation>>>;

/// Convert an already-reduced `DOP_SPAWN_REQUEST` option list into the wire
/// representation, preserving every element.
///
/// `link` and `monitor` map to the named `SpawnOption` variants because that is
/// what `erly-erldist`'s encoder emits for them; everything else rides as
/// `SpawnOption::Other`, whose encoder is the identity. Rebuilding the list
/// from a set of recognised keys would silently drop options the peer
/// understands and this crate does not -- the exact failure OTP avoids by
/// forwarding the caller's list verbatim.
///
/// # Errors
///
/// Returns `Err` when an option element cannot be ETF-encoded, or when the
/// term is not a proper list (the BIF rejects an improper `Opts` before it can
/// reach here, so a non-list is an internal inconsistency, not peer input).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn spawn_options_from_term(options: &Term) -> Result<Vec<erly_erldist::SpawnOption>, DistError> {
    use erly_erldist::SpawnOption;
    let mut out = Vec::new();
    let mut cur = options;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(out),
            ReprView::Cons(head, tail) => {
                out.push(match head.view() {
                    ReprView::Atom(a) if a.atom().as_str() == "link" => SpawnOption::Link,
                    ReprView::Atom(a) if a.atom().as_str() == "monitor" => SpawnOption::Monitor,
                    _ => SpawnOption::Other(dream_to_etf(head)?),
                });
                cur = tail;
            }
            _ => {
                return Err(DistError::UnsupportedTermShape {
                    reason: "spawn request option list is not a proper list",
                });
            }
        }
    }
}

/// Distribution capabilities advertised by DREAM.
///
/// The advertised set covers every opcode and feature a real OTP peer
/// negotiates today: the OTP-26 mandatory bits (`DFLAG_V4_NC` for 64-bit node
/// containers, `DFLAG_UNLINK_ID` for the OTP-23 unlink protocol, plus the
/// OTP-25 mandatory digest and big-creation bits), the atom-cache
/// distribution header, separate-ETF-payload EXIT signals, alias delivery,
/// cross-node monitors by pid and registered name, send-side fragmentation
/// and inbound reassembly, the OTP-28 unified alternative-action signal, and
/// Unicode-preserving remote I/O requests. `erly-erldist` negotiates these
/// advertised capabilities with the peer.
///
/// `published` controls whether `DFLAG_PUBLISHED` is advertised. A published
/// node is a *visible* node (`erl -name` / `-sname`); a node that omits it
/// is *hidden* (`erl -hidden`), excluded from `nodes/0` and the global name
/// registry. The initiator path leaves it off (a dialing client's own
/// visibility is established by its EPMD registration, not the connect
/// flags), and the acceptor chooses the value from its visibility
/// configuration.
///
/// Upgrade a synthesized legacy exit reply to its `DFLAG_EXIT_PAYLOAD` wire
/// variant at the connection flush boundary.
///
/// Replies synthesized while applying retained inbound events are built in the
/// base shape because no connection is in scope there. The sender picks the
/// negotiated variant at flush, mirroring OTP's `erts_dsig_send_exit` /
/// `erts_dsig_send_exit2` /
/// `erts_dsig_send_m_exit`, which consult dflags at the connection. With the
/// flag clear (or for any non-exit reply) the message passes through
/// unchanged.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn select_exit_payload_variants(msg: DistMessage, exit_payload: bool) -> DistMessage {
    if !exit_payload {
        return msg;
    }
    match msg {
        DistMessage::Exit {
            from,
            to,
            reason,
            trace_token,
        } => DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        },
        DistMessage::Exit2 {
            from,
            to,
            reason,
            trace_token,
        } => DistMessage::PayloadExit2 {
            from,
            to,
            reason,
            trace_token,
        },
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        },
        other => other,
    }
}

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

/// Poll one peer connection for incoming events and route them.
///
/// Shared by [`DistClient::poll_all`] (outbound-initiated peers),
/// [`crate::server::DistServer::poll_all`] (inbound-accepted peers), and the
/// node coordinator's unified multi-peer pool, which drives each
/// [`PeerConnection`] directly via [`PeerConnection::poll`]. An accepted
/// connection yields the same [`DistConnection`] as a dialed one, so the inbound
/// control-message path is identical regardless of which side opened the socket.
///
/// Returns `Ok(Some(routed))` for a live connection (number of messages
/// routed), or `Ok(None)` if the connection closed or hit a fatal bad frame and
/// should be dropped by the caller.
///
/// # Errors
///
/// Returns `Err` only when the underlying transport returned a typed error
/// other than a clean close (broken pipe, malformed frame, ETF decode error
/// that is not an atom-cap overflow). A closed or bad-frame connection
/// returns `Ok(None)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) async fn poll_peer(
    peer: &mut PeerConnection,
    proc_table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) -> Result<Option<usize>, DistError> {
    peer.ensure_routable()?;
    if peer.quarantine_cleanup_overflow(proc_table, atom_table) {
        return Ok(None);
    }
    // Gather socket I/O, then route through the standalone ProcessTable
    // reference path. These are the same two phases the node coordinator
    // drives concurrently across its peers. Here they run back-to-back for the
    // single-peer client/server callers.
    let events = peer.conn.poll().await?;
    let outcome = peer.route_events(events, proc_table, atom_table).await?;
    Ok(match outcome.closed {
        Some(_) => None,
        None => Some(outcome.routed),
    })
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
}

/// Failure to commit one selected prepared send to its exact live peer.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
        if self.pending_local_activation.is_some() {
            return Err(DistError::DynamicNameAdoptionPending);
        }
        Ok(())
    }

    /// Validate the exact peer before a caller moves segmented ETF terms into
    /// the prepared-send source.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn preflight_selected_preencoded_send(&self) -> Result<(), DistError> {
        self.ensure_routable()
    }

    /// Compute the exact combined ETF term allowance for one selected send.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_selected_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure> {
        self.conn.prepare_preencoded_send(send)
    }

    /// Frame one selected spawn request through this exact negotiated peer.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn prepare_selected_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure> {
        self.conn.prepare_preencoded_spawn_request(request)
    }

    /// Frame one spawn reply through this exact negotiated peer.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Turn a cleanup-budget overflow into an ordinary direct-driver nodedown.
    ///
    /// Returning `true` tells the owner to drop this connection. The registry
    /// keeps the peer quarantined until applying the node-down event retires all
    /// retained cleanup for it, so no relationship is silently forgotten.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn quarantine_cleanup_overflow(
        &self,
        proc_table: &mut ProcessTable,
        atom_table: &Arc<AtomTable>,
    ) -> bool {
        let peer_node = self.conn.peer_name();
        if !proc_table.take_dist_spawn_cleanup_quarantine(&peer_node) {
            return false;
        }
        let link_pairs = self
            .dist_links
            .links_on_nodedown()
            .into_iter()
            .map(|(local, remote)| (local, DreamPid::external(remote)))
            .collect();
        let local_monitors = self
            .local_monitors
            .entries_on_nodedown()
            .into_iter()
            .map(|entry| {
                let recipient = match entry.recipient {
                    DistLocalMonitorRecipient::Process(pid) => DistMonitorRecipient::Process(pid),
                    DistLocalMonitorRecipient::ChannelAlias { .. } => {
                        DistMonitorRecipient::ChannelAlias
                    }
                };
                let target = match entry.wire_target {
                    MonitorTarget::Pid(pid) => DistMonitorObject::Pid(DreamPid::external(pid)),
                    MonitorTarget::Name(name) => DistMonitorObject::Name(name.as_str().to_owned()),
                };
                (recipient, entry.ref_, target)
            })
            .collect();
        apply_events_to_table(
            vec![DreamDistEvent::NodeDown {
                node: peer_node,
                cause: DistInboxNodeDownCause::ConnectionClosed,
                is_hidden: !self.negotiated_flags.contains(DFlag::Published),
                notify_node_observers: true,
                link_pairs,
                local_monitors,
            }],
            proc_table,
            atom_table,
        );
        true
    }

    /// Assemble a `PeerConnection` from a freshly handshaked transport, wiring
    /// the `+zdbbl` distribution output-queue back-pressure.
    ///
    /// Mints the distribution controller port (OTP `dep->cid`, reported as the
    /// `Port` element of the `busy_dist_port` monitor message) from the local
    /// node identity + the peer creation and builds the [`DistOutQueue`]. Both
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
        // OTP's `cid` is the local node's distribution controller port. DREAM has
        // no real dist port, so synthesise one on the local node with the peer
        // creation as an opaque, per-connection id (stable for the connection's
        // lifetime). `None` local node (bare pre-registration client) yields no
        // dist port -- no `+zdbbl` monitor can meaningfully fire there.
        let dist_port = local_node.as_ref().map(|node| {
            dreamvm_term::Port::external(erly_symbols::Port::new(
                node.clone(),
                peer_creation as u64,
                local_creation,
            ))
        });
        let out_queue = DistOutQueue::new(busy_limit, dist_port);
        // BOTH transports now use the accumulating producer (plaintext via erly's
        // non-blocking `try_flush`, TLS via the rustls non-blocking flush), so
        // neither attaches the watermark-driving traffic observer. `send_term` /
        // `send_reg` drive the `+zdbbl` watermark explicitly via
        // `note_frame_queued` (up-crossing) and `reconcile_flushed`
        // (down-crossing) off the transport's real pending bytes. Attaching the
        // observer's per-frame `observe_outbound` would DOUBLE-drive it -- its
        // per-frame drain clears the busy flag the accumulating crossing
        // detection relies on, so a genuine crossing across sends would be missed.
        // The accounting-only observer installed by the `From` conversion stays
        // in place; it still feeds `statistics(io)`.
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
        let busy_limit = self.out_queue.shared().limit();
        let dist_port = domain
            .mint_port(self.peer_creation as u64)
            .expect("an activated VM domain mints an in-range distribution port");
        self.out_queue = DistOutQueue::new(busy_limit, Some(dist_port));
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

    /// Poll this connection for incoming events and route them.
    ///
    /// The single-peer drive primitive that the node coordinator's unified
    /// multi-peer pool calls per peer. Returns `Ok(Some(routed))` for a
    /// live connection (number of messages routed), or `Ok(None)` if the
    /// connection closed or hit a fatal bad frame and should be dropped by the
    /// caller. A `None` is the
    /// `DistEvent::Closed`/`BadFrame` signal the pool acts on).
    ///
    /// Shares the exact inbound path with [`DistClient::poll_all`] and
    /// [`crate::server::DistServer::poll_all`] (via the private `poll_peer`
    /// helper), so direction (inbound-accepted vs outbound-dialed) is irrelevant
    /// to routing.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Otherwise
    /// propagates `DistError::Connection`/`DistError::Tls` if the inbound
    /// transport read fails, or whatever [`Self::route_events`] returns for
    /// a non-close routing failure (a wire-level reply send that fails for a
    /// reason other than a clean close, or an identity/control-field error
    /// while applying a routed event). A peer close is reported as
    /// `Ok(None)`, not `Err`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn poll(
        &mut self,
        proc_table: &mut ProcessTable,
        atom_table: &Arc<AtomTable>,
    ) -> Result<Option<usize>, DistError> {
        poll_peer(self, proc_table, atom_table).await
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
    /// ([`route_events`](Self::route_events)) then runs sequentially against the
    /// standalone reference backend supplied by this API.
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

    /// Route a batch through the standalone `ProcessTable` reference phase.
    ///
    /// The *second* phase: records connection-level link/monitor state, routes
    /// each `DistEvent::Message` by first collecting into a [`DreamDistEvent`]
    /// via [`collect_dist_events_for_recipient`] without touching the reference
    /// backend, then applying via [`apply_events_to_table`] and flushing any reply
    /// (e.g. `UNLINK_ID_ACK`)
    /// back over this connection, and reporting a close
    /// ([`DistEvent::Closed`]/[`DistEvent::BadFrame`]) as a [`NodeDownCause`] in
    /// [`PollOutcome::closed`]. Splitting gather from route lets the node drive
    /// the I/O wait concurrently while keeping routing single-threaded.
    ///
    /// This uses the two-phase collect-and-apply pattern:
    /// `collect_dist_events` pushes a `DreamDistEvent` into a per-message
    /// temporary inbox (no `ProcessTable` side effects); `apply_events_to_table`
    /// drains that inbox and performs the `ProcessTable` mutations. The
    /// production node path instead uses a persistent inbox drained into
    /// ProcessState and ResidentStore by the scheduler.
    ///
    /// # Connection-level recording
    ///
    /// Connection-level `dist_links` / `dist_monitors` recording on
    /// `PeerConnection` still happens here (before the collect call). The
    /// production path moves resident writes to the scheduler, while
    /// connection-level bookkeeping stays dist-side.
    ///
    /// # Errors
    ///
    /// Returns `Err` if a transport send needed for a wire-level reply
    /// (UNLINK_ID_ACK, noproc MONITOR_P_EXIT, spawn-reply cleanup) fails for a
    /// reason other than a typed clean close, or if the gather phase raised a
    /// non-close error. A peer close surfaces as `Ok` with
    /// [`PollOutcome::closed`] set rather than as `Err`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn route_events(
        &mut self,
        events: Vec<DistEvent>,
        proc_table: &mut ProcessTable,
        atom_table: &Arc<AtomTable>,
    ) -> Result<PollOutcome, DistError> {
        self.ensure_routable()?;
        if self.quarantine_cleanup_overflow(proc_table, atom_table) {
            return Ok(PollOutcome {
                routed: 0,
                closed: Some(NodeDownCause::ConnectionClosed),
            });
        }
        let mut routed = 0usize;
        // The collect phase's staging inbox. One wire message produces at most
        // one `DreamDistEvent` and the apply phase drains the inbox before the
        // next message is collected, so one inbox serves the whole batch: the
        // per-message form allocated and dropped an `Arc<DistInboxInner>` for
        // every frame.
        let (tx, rx) = DistInbox::new_in_domain(proc_table.identity_domain().clone());
        for event in events {
            match event {
                DistEvent::Message(msg) => {
                    let peer_node = self.conn.peer_name();
                    validate_peer_bound_control_source(msg.as_ref(), &peer_node)?;
                    let monitor_exit =
                        self.monitor_exit_route(msg.as_ref(), proc_table.identity_domain())?;
                    // Record link/monitor state on `PeerConnection` so the node
                    // coordinator can drive the reverse DOP_EXIT / DOP_MONITOR_P_EXIT
                    // when a local target exits, and the nodedown fan-out when the
                    // peer drops. The production path moves resident writes to
                    // the scheduler; connection state stays with the connection.
                    match msg.as_ref() {
                        DistMessage::Link { from, to } => {
                            let domain = proc_table.identity_domain();
                            let key = domain.classify_pid(to.clone(), None)?;
                            if key.local_parts(domain).is_some()
                                || to.node() == domain.wire_identity().atom()
                            {
                                // Same-node stale-incarnation targets are
                                // deliberately recorded too. The scheduler
                                // cannot address them as resident processes,
                                // but OTP still replies with EXIT noproc and
                                // this exact connection-owned pair supplies
                                // the wire identities for that reply.
                                self.dist_links.insert(key, from.clone());
                            }
                        }
                        DistMessage::UnlinkId { from, to, .. } => {
                            let key = proc_table
                                .identity_domain()
                                .classify_pid(to.clone(), None)?;
                            if key.local_parts(proc_table.identity_domain()).is_some() {
                                self.dist_links.remove(&key, from);
                            }
                        }
                        DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Pid(target),
                            ref_,
                        } => {
                            let key = proc_table
                                .identity_domain()
                                .classify_pid(target.clone(), None)?;
                            if key.local_parts(proc_table.identity_domain()).is_some() {
                                self.dist_monitors.insert(ref_.clone(), key, from.clone());
                            }
                        }
                        DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Name(name),
                            ref_,
                        } => {
                            // Reserve the ref immediately. The scheduler binds
                            // it to the process selected by the authoritative
                            // name lookup after it applies MonitorPName.
                            self.dist_monitors.insert_named(
                                ref_.clone(),
                                name.clone(),
                                from.clone(),
                            );
                        }
                        DistMessage::DemonitorP { ref_, .. } => {
                            // Removal: strip unconditionally (idempotent).
                            self.dist_monitors.remove(ref_);
                        }
                        _ => {}
                    }

                    // Phase 1: collect without resident authority.
                    // Push onto the batch's staging inbox. A single wire message
                    // produces at most one DreamDistEvent; using the inbox here is
                    // the same event boundary used by the persistent inbox.
                    let pushed = collect_dist_events_for_recipient(
                        msg.as_ref(),
                        atom_table,
                        &tx,
                        &peer_node,
                        monitor_exit.clone(),
                    );
                    // AtomCapExceeded: close the connection -- a flooding peer
                    // tried to exhaust the atom table. Emit a warning and stop
                    // processing. OTP source: external.c `erts_atom_put` returns
                    // THE_NON_VALUE when the table is full; erts_dist_command/3
                    // tears down the connection.
                    let pushed = match pushed {
                        Err(DistError::AtomCapExceeded { .. }) => {
                            let peer_name = self.conn.peer_name();
                            tracing::warn!(
                                peer = %peer_name,
                                "dist: atom table cap exceeded on inbound frame from peer; \
                                 closing connection to prevent atom table exhaustion"
                            );
                            return Ok(PollOutcome {
                                routed,
                                closed: Some(NodeDownCause::ConnectionClosed),
                            });
                        }
                        Err(error) => return Err(error),
                        Ok(v) => v,
                    };

                    if pushed {
                        if let Some((ref_, _)) = monitor_exit {
                            self.local_monitors.remove_entry(&ref_);
                        }
                        // Phase 2: apply through the standalone ProcessTable
                        // reference backend and emit wire replies.
                        let dream_events: Vec<DreamDistEvent> = rx.drain();
                        let outcome = apply_events_to_table(dream_events, proc_table, atom_table);
                        // S1 audit fix: count only events that produced an
                        // observable effect (mailbox delivery, signal push,
                        // reply, or monitor-table mutation). A `Send` to a
                        // dead pid is silently dropped and must NOT inflate
                        // the `routed` metric -- matching legacy
                        // silent-drop accounting.
                        routed += outcome.delivered;

                        // Record the dist-side reverse link for every
                        // SPAWN_REQUEST-with-link that spawned a child. This is
                        // the same `dist_links` insert a DOP_LINK performs above
                        // (Q2 recording) -- it drives the reverse DOP_EXIT when
                        // the local child later exits. Without it the link is
                        // cosmetic (child-side only). OTP: `erts_link_dist_insert`
                        // on the child's DIST_PROC link (`erl_process.c:13065`).
                        for (child, remote_parent) in outcome.spawn_links {
                            self.dist_links.insert(child, remote_parent);
                        }

                        // Parallel to spawn_links: record the dist-side reverse
                        // monitor for every SPAWN_REQUEST-with-monitor that
                        // spawned a child. Keyed on the spawn ref, it drives the
                        // reverse DOP_MONITOR_P_EXIT when the local child exits
                        // (`notify_local_exit` drains `dist_monitors`). Without
                        // it the monitor is cosmetic (child-side only). OTP:
                        // `erts_monitor_dist_insert` on the child's DIST_PROC
                        // monitor (`erl_process.c:13077`).
                        for (spawn_ref, child, remote_watcher) in outcome.spawn_monitors {
                            self.dist_monitors.insert(spawn_ref, child, remote_watcher);
                        }

                        // Name lookup happened in apply_events_to_table. Bind
                        // the reserved ref to that exact process now; demonitor
                        // must not repeat the name lookup after a re-registration.
                        for (ref_, target) in outcome.name_monitor_binds {
                            self.dist_monitors.bind_named(&ref_, target);
                        }

                        // Apply initiator-side relationships confirmed by a
                        // spawn reply. The compatibility router cannot touch
                        // connection-owned state, so the action travels in its
                        // outcome rather than lingering in a standalone
                        // ProcessTable queue
                        // that this direct path never drains.
                        for action in outcome.spawn_reply_actions {
                            match action {
                                DistSpawnReplyAction::Demonitor(entry) => {
                                    self.send_demonitor_p_target(
                                        &entry.watcher,
                                        &entry.target,
                                        &entry.ref_,
                                    )
                                    .await?;
                                }
                                DistSpawnReplyAction::Monitor(entry) => self
                                    .bind_spawn_reply_monitor(
                                        entry.ref_,
                                        entry.watcher,
                                        &entry.child,
                                    ),
                                DistSpawnReplyAction::Link(entry) => match entry.outcome {
                                    DistSpawnLinkOutcome::Bind => {
                                        self.bind_spawn_reply_link(&entry.requester, &entry.child)
                                    }
                                    DistSpawnLinkOutcome::Exit(reason) => {
                                        self.send_spawn_link_exit(
                                            &entry.requester,
                                            &entry.child,
                                            reason.as_term(),
                                        )
                                        .await?;
                                    }
                                },
                            }
                        }

                        // Flush any wire-level replies (UNLINK_ID_ACK, noproc
                        // MONITOR_P_EXIT) back to the peer.
                        //
                        // Exempt from local-node resolution: these replies echo
                        // identity fields the *remote* peer addressed (the UNLINK_ID
                        // from/to, the MONITOR_P_EXIT from = the to the peer
                        // monitored), which already carry DREAM's registered node as
                        // the peer observed them on the inbound frame.
                        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
                        for reply in outcome.replies {
                            if let DistMessage::MonitorPExit { ref_, .. }
                            | DistMessage::PayloadMonitorPExit { ref_, .. } = &reply
                            {
                                // The optimistic inbound monitor reservation is
                                // finished by an immediate noproc reply.
                                self.dist_monitors.remove(ref_);
                            }
                            self.dispatch_control(select_exit_payload_variants(
                                reply,
                                exit_payload,
                            ))?;
                        }
                    } else {
                        // The event collector is the sole wire-ingress
                        // classifier. A stale target or benign unsupported
                        // payload is deliberately skipped here; replaying it
                        // through the legacy visible-field normalizer could
                        // remint stale authority against a recycled process.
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
                DistEvent::Tick => {} // handled by the codec internally
                DistEvent::BadFrame { .. } => {
                    // erly treats an unsupported/undecodable control op (e.g.
                    // DOP_UNLINK, op 4) as a fatal protocol error surfaced here
                    // as BadFrame; close the connection. No live peer remains
                    // once a frame is unparseable, so this folds to noconnection.
                    return Ok(PollOutcome {
                        routed,
                        closed: Some(NodeDownCause::BadFrame),
                    });
                }
                // Fragment frames: erly reassembles these at the codec level when
                // DFLAG_FRAGMENTS is negotiated (delivering DistEvent::Message
                // instead). A FragmentFrame reaching DREAM means the peer sent a
                // fragment frame without DFLAG_FRAGMENTS being negotiated by both
                // sides -- a protocol violation. Skip non-fatally.
                DistEvent::FragmentFrame {
                    seq_id,
                    frag_id,
                    is_header,
                } => {
                    tracing::debug!(
                        seq_id,
                        frag_id,
                        is_header,
                        "dist: received fragment frame (route_events path) from \
                         peer without DFLAG_FRAGMENTS negotiation -- skipping"
                    );
                }
            }
        }
        Ok(PollOutcome {
            routed,
            closed: None,
        })
    }

    /// Route a batch of gathered events through a persistent [`DistInboxSender`].
    ///
    /// Unlike [`Self::route_events`], this method does not mutate resident state
    /// inline. It pushes each decoded [`DreamDistEvent`] onto the inbox, and the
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
    /// As in [`Self::route_events`], `dist_links` and `dist_monitors` are
    /// recorded on `PeerConnection` before the event enters the inbox. Only
    /// resident writes move to the scheduler.
    ///
    /// # Return value
    ///
    /// Returns a [`PollOutcome`] where `routed` counts events pushed onto the
    /// inbox (one per wire message that produced a `DreamDistEvent`). Events
    /// for which `collect_dist_events` returned `false` (deferred ops,
    /// conversion errors) do not count.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Returns
    /// `DistError::PeerSourceMismatch` if a LINK/UNLINK_ID/UNLINK_ID_ACK/
    /// MONITOR_P/DEMONITOR_P/EXIT/PAYLOAD_EXIT/EXIT2/PAYLOAD_EXIT2 message's
    /// source pid names a node other than this connection's negotiated peer.
    /// Returns `DistError::IdentityClassification` if a control message
    /// carries a malformed wire pid or reference. Otherwise propagates
    /// whatever [`collect_dist_events_for_recipient`] returns for a given
    /// message, EXCEPT `DistError::AtomCapExceeded`: that variant is caught
    /// here and folded into `Ok(PollOutcome { closed: Some(..), .. })`
    /// instead of an `Err`, closing the connection to bound atom-table
    /// growth from a flooding peer. A transport error while sending the
    /// optimistic `UNLINK_ID_ACK` reply is folded the same way when it is a
    /// physical `DistError::Connection` or `DistError::Tls`; any other send
    /// failure propagates.
    pub async fn route_events_to_inbox(
        &mut self,
        events: Vec<DistEvent>,
        inbox: &DistInboxSender,
        atom_table: &Arc<AtomTable>,
    ) -> Result<PollOutcome, DistError> {
        self.ensure_routable()?;
        let mut routed = 0usize;
        for event in events {
            match event {
                DistEvent::Message(msg) => {
                    let peer_node = self.conn.peer_name();
                    validate_peer_bound_control_source(msg.as_ref(), &peer_node)?;
                    let monitor_exit =
                        self.monitor_exit_route(msg.as_ref(), inbox.identity_domain())?;
                    // --- Q2: connection-level recording (dist-side, before collect) ---
                    match msg.as_ref() {
                        DistMessage::Link { from, to } => {
                            let domain = inbox.identity_domain();
                            let key = domain.classify_pid(to.clone(), None)?;
                            if key.local_parts(domain).is_some()
                                || to.node() == domain.wire_identity().atom()
                            {
                                // Retain same-node stale targets so the
                                // queued-noproc drain can remove the exact
                                // pair and emit EXIT from the stale pid.
                                self.dist_links.insert(key, from.clone());
                            }
                        }
                        DistMessage::UnlinkId { from, to, .. } => {
                            let key = inbox.identity_domain().classify_pid(to.clone(), None)?;
                            if key.local_parts(inbox.identity_domain()).is_some() {
                                self.dist_links.remove(&key, from);
                            }
                        }
                        DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Pid(target),
                            ref_,
                        } => {
                            let key = inbox.identity_domain().classify_pid(target.clone(), None)?;
                            if key.local_parts(inbox.identity_domain()).is_some() {
                                self.dist_monitors.insert(ref_.clone(), key, from.clone());
                            }
                        }
                        DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Name(name),
                            ref_,
                        } => {
                            self.dist_monitors.insert_named(
                                ref_.clone(),
                                name.clone(),
                                from.clone(),
                            );
                        }
                        DistMessage::DemonitorP { ref_, .. } => {
                            // Removal is idempotent; strip unconditionally.
                            self.dist_monitors.remove(ref_);
                        }
                        _ => {}
                    }

                    // --- Collect: push DreamDistEvent to persistent inbox. ---
                    // `collect_dist_events` pushes at most one event per wire
                    // message. Returns `true` when pushed, `false` for skipped
                    // / unsupported variants.
                    let pushed_result = collect_dist_events_for_recipient(
                        msg.as_ref(),
                        atom_table,
                        inbox,
                        &peer_node,
                        monitor_exit.clone(),
                    );
                    // AtomCapExceeded: close the connection cleanly.
                    // OTP: erts_atom_put -> THE_NON_VALUE -> connection torn down.
                    let pushed = match pushed_result {
                        Err(DistError::AtomCapExceeded { .. }) => {
                            let peer_name = self.conn.peer_name();
                            tracing::warn!(
                                peer = %peer_name,
                                "dist: atom table cap exceeded on inbound frame from peer; \
                                 closing connection to prevent atom table exhaustion"
                            );
                            return Ok(PollOutcome {
                                routed,
                                closed: Some(NodeDownCause::ConnectionClosed),
                            });
                        }
                        Err(error) => return Err(error),
                        Ok(v) => v,
                    };

                    if pushed {
                        if let Some((ref_, _)) = monitor_exit {
                            self.local_monitors.remove_entry(&ref_);
                        }
                        routed += 1;

                        // Emit wire replies without resident authority.
                        // Only UNLINK_ID_ACK is emitted optimistically here.
                        // MONITOR_P noproc reply is handled scheduler-side (Q1).
                        if let DistMessage::UnlinkId { id, from, to } = msg.as_ref()
                            && *id != 0
                        {
                            // ACK: from = our local pid (to), to = remote unlinker (from).
                            // Optimistic: ack even if the local pid has exited
                            // (the link is already gone in that case; the ack
                            // is harmless and prevents the remote's unlink
                            // state machine from hanging).
                            //
                            // A transport error while sending this optimistic ack
                            // means the peer's connection is already gone -- most
                            // often the peer sent UNLINK_ID and immediately closed,
                            // so the same poll batch also carries a `Closed` event.
                            // Fold that into a clean ConnectionClosed (as the
                            // AtomCapExceeded arm above does, and as the gather
                            // phase folds `DistError::Connection`) rather than
                            // propagating an `Err` that would abort routing for
                            // every other peer this cycle and drop the clean
                            // node-down. A non-transport error is a genuine bug and
                            // still propagates.
                            if let Err(err) = self.dispatch_control(DistMessage::UnlinkIdAck {
                                id: *id,
                                from: to.clone(),
                                to: from.clone(),
                            }) {
                                match err {
                                    DistError::Connection(_) | DistError::Tls(_) => {
                                        return Ok(PollOutcome {
                                            routed,
                                            closed: Some(NodeDownCause::ConnectionClosed),
                                        });
                                    }
                                    other => return Err(other),
                                }
                            }
                        }
                    }
                    // If collect returned false (genuinely unsupported variant:
                    // AliasSend, AltactSigSend), the message is silently dropped
                    // in the inbox path. No proc_table shim is available here.
                    //
                    // NOTE: SpawnRequest IS collected here (returns true) and
                    // drained scheduler-side by `drain_dist_inbox`, which parks
                    // a `PendingDistSpawnReply`; the daemon's
                    // `flush_pending_dist_spawn_req_replies` flushes the wire
                    // reply and records the dist-side link (`dist_links`) and/or
                    // monitor (`dist_monitors`) in `DreamNode::send_spawn_reply`.
                    // It is NOT dropped.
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
                DistEvent::Tick => {}
                DistEvent::BadFrame { .. } => {
                    return Ok(PollOutcome {
                        routed,
                        closed: Some(NodeDownCause::BadFrame),
                    });
                }
                // Fragment frames: when DFLAG_FRAGMENTS is negotiated (the default
                // in normal negotiation), erly reassembles fragment sequences at the codec
                // level and delivers DistEvent::Message once the last fragment
                // arrives. A FragmentFrame reaching DREAM here means the peer sent
                // a fragment without DFLAG_FRAGMENTS being in the negotiated set --
                // a protocol violation by the peer. Skip non-fatally.
                //
                // OTP wire refs: erts/emulator/beam/external.h DIST_FRAG_HEADER/'E',
                //   DIST_FRAG_CONT/'F'; erts/emulator/beam/dist.h DFLAG_FRAGMENTS=0x800000.
                DistEvent::FragmentFrame {
                    seq_id,
                    frag_id,
                    is_header,
                } => {
                    tracing::debug!(
                        seq_id,
                        frag_id,
                        is_header,
                        "dist: received fragment frame (route_events_to_inbox path) \
                         from peer without DFLAG_FRAGMENTS negotiation -- skipping"
                    );
                }
            }
        }
        Ok(PollOutcome {
            routed,
            closed: None,
        })
    }

    /// Record that local `watcher` monitors remote `target` under `ref_`.
    ///
    /// The outbound counterpart of the inbound `MONITOR_P` recording in
    /// [`route_events`](Self::route_events): the dist `monitor/2` BIF surface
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
    /// exits, and the `noconnection` EXIT fan-out (`links_on_nodedown`) if the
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
    /// [`DistLocalMonitorTable::entries_on_nodedown`] can resolve the monitor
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

    /// Reject the link created by a successful reply after abandon/requester exit.
    ///
    /// OTP sends an ordinary link exit from the requester to the new child with
    /// reason `abandoned` after explicit abandon, or with the requester's actual
    /// exit reason when the requester died while the request was pending. The
    /// initiator retains no connection link.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if this connection is
    /// a quarantined NameMe dial still awaiting identity adoption. Returns
    /// `DistError::UnsupportedTermShape` if `reason` contains a term shape
    /// ETF cannot encode. Otherwise returns `DistError::Connection`
    /// (plaintext) or `DistError::Tls` (TLS) if the wire send fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_spawn_link_exit(
        &mut self,
        requester: &DreamPid,
        child: &DreamPid,
        reason: &Term,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let reason = dream_to_etf(reason)?;
        let wire_child = child.to_erly();
        self.dist_links.remove(requester, &wire_child);
        // Pick `DOP_PAYLOAD_EXIT` vs the legacy `DOP_EXIT` from the peer's
        // negotiated `DFLAG_EXIT_PAYLOAD` (the encoder assigns a fixed opcode
        // per variant, so the sender chooses). Mirrors OTP `erts_dsig_send_exit`
        // (`dist.c:1772-1784`).
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        self.dispatch_control(exit_signal(
            exit_payload,
            requester.to_erly(),
            wire_child,
            reason,
            None,
        ))
    }

    /// Consume a selected owned reason and reject one remote spawn link.
    ///
    /// Routing is validated before conversion. The connection link is removed
    /// only after the complete reason is an ETF value, so a conversion failure
    /// cannot partially mutate the connection relationship table.
    ///
    /// # Errors
    ///
    /// Returns the same routing, conversion, and transport errors as
    /// [`send_spawn_link_exit`](Self::send_spawn_link_exit).
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Send `DOP_EXIT2` to the peer (a direct `erlang:exit/2` to a remote pid).
    ///
    /// The wire op is `{DOP_EXIT2, From, To, Reason}`, or the
    /// `DOP_PAYLOAD_EXIT2` variant (reason carried as a separate, fragmentable
    /// payload) when the peer negotiated `DFLAG_EXIT_PAYLOAD`. The
    /// `erly-erldist` encoder assigns a fixed opcode per `DistMessage` variant,
    /// so the sender, not the codec, selects the variant from the negotiated
    /// flag (see the private `choose_exit2_signal` helper). `exit/2` is NOT link-propagated and
    /// creates no connection-level bookkeeping: it is a one-directional exit
    /// signal. The retained local `from` pid projects the current wire identity.
    ///
    /// # Errors
    ///
    /// Returns `Err` if ETF encoding fails (unsupported term shape) or the
    /// wire send fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_exit2(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
        reason: &Term,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_from = from.to_erly();
        let reason_etf = dream_to_etf(reason)?;
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        self.dispatch_control(choose_exit2_signal(
            exit_payload,
            wire_from,
            to.to_erly(),
            reason_etf,
            None,
        ))?;
        Ok(())
    }

    /// Consume a selected owned reason into one outbound `DOP_EXIT2`.
    ///
    /// # Errors
    ///
    /// Returns a routing, owned-projection, unsupported-wire-shape, or
    /// transport error before reporting delivery.
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Publish one already encoded selected `DOP_EXIT2` control operation.
    ///
    /// The node coordinator uses this after converting the reason and optional
    /// sequential token as one source-owned preparation. No term traversal or
    /// source ownership remains at this destination terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn send_exit2_preencoded(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
        reason: EtfTerm,
        trace_token: Option<EtfTerm>,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        let wire_from = from.to_erly();
        let exit_payload = self.negotiated_flags.contains(DFlag::ExitPayload);
        self.dispatch_control(choose_exit2_signal(
            exit_payload,
            wire_from,
            to.to_erly(),
            reason,
            trace_token,
        ))?;
        Ok(())
    }

    /// Send an `erlang:exit/2` signal targeting a remote process ALIAS.
    ///
    /// The alias-ref analogue of [`send_exit2`](Self::send_exit2): an
    /// `exit(ExternalAliasRef, Reason)` is routed through the same OTP path as
    /// `exit/2` against a pid, emitting a `DOP_ALTACT_SIG_SEND` exit signal
    /// (`ERTS_DOP_ALTACT_SIG_FLG_EXIT | ERTS_DOP_ALTACT_SIG_FLG_ALIAS`) whose
    /// `To` is the alias ref and whose payload is the exit reason. Returns
    /// `Ok(false)` when the peer has not negotiated `DFLAG_ALTACT_SIG` (no
    /// legacy wire form carries an exit to an alias, so the signal is dropped;
    /// `exit/2` is best-effort and always returns `true` to the caller).
    ///
    /// The alias ref names the OWNING peer node and is preserved verbatim (it is
    /// foreign identity); the retained `from` and any local identities in the
    /// DREAM reason term project their current wire identity during encoding.
    ///
    /// # EEP-76 priority
    ///
    /// `priority` is the `exit/3 [priority]` option. When set, OTP tags the
    /// `DOP_ALTACT_SIG_SEND` exit with `ERTS_DOP_ALTACT_SIG_FLG_PRIO` so the
    /// owning node delivers the alias-targeted exit message ahead of ordinary
    /// mailbox traffic if the alias is an active priority alias. The bit is
    /// carried verbatim: the sending node cannot verify the remote alias's
    /// priority-ness, so the receiver downgrades it if not. Without
    /// `DFLAG_ALTACT_SIG` there is no wire form for an exit-to-alias at all,
    /// so the signal is dropped (`Ok(false)`) regardless of `priority`.
    ///
    /// # Errors
    ///
    /// Returns `Err` if ETF encoding fails or the wire send fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_exit2_alias(
        &mut self,
        from: &DreamPid,
        alias: &DreamRef,
        reason: &Term,
        priority: bool,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        if !self.negotiated_flags.contains(DFlag::AltactSig) {
            return Ok(false);
        }
        let wire_from = from.to_erly();
        let reason_etf = dream_to_etf(reason)?;
        self.dispatch_control(DistMessage::AltactSigSend {
            from: wire_from,
            to: AltactTarget::Alias(alias.to_erly()),
            is_exit: true,
            prio: priority,
            payload: reason_etf,
            trace_token: None,
        })?;
        Ok(true)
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn admits_selected_alias_exit(&self) -> Result<bool, DistError> {
        self.ensure_routable()?;
        Ok(self.negotiated_flags.contains(DFlag::AltactSig))
    }

    /// Publish one already encoded selected alias exit and optional token.
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Send a detached DREAM term message to `to` over this connection.
    ///
    /// Encodes `msg` to ETF and wraps it in a `DOP_SEND_SENDER_TT` when the peer
    /// negotiated `DFLAG_SEND_SENDER` and a `from` pid is supplied AND `trace_token`
    /// is `Some`; in `DOP_SEND_SENDER` when `DFLAG_SEND_SENDER` is negotiated but no
    /// token; in `DOP_SEND_TT` when no `DFLAG_SEND_SENDER` but token is `Some`;
    /// otherwise plain `DOP_SEND`. The single-peer outbound primitive the node pool
    /// routes through after resolving `to.node()` to this connection.
    ///
    /// `trace_token` carries the sender's active `seq_trace` token, already
    /// updated and serialized as the detached 5-tuple
    /// `{Flags, Label, Serial, SenderPid, LastCnt}`. When present, it is attached
    /// to the control message, causing the peer to decode a `DOP_SEND_TT` /
    /// `DOP_SEND_SENDER_TT` opcode and install the token on the receiving
    /// process via `ERL_MESSAGE_TOKEN`.
    ///
    /// When `priority` is set, a sender pid is available, and the peer
    /// negotiated `DFLAG_ALTACT_SIG`, the same payload uses
    /// `DOP_ALTACT_SIG_SEND` with its priority flag. Without that negotiated
    /// capability the payload uses the compatible ordinary send opcode.
    ///
    /// Local identities retain their VM domain and project its current node and
    /// creation during ETF conversion. No node-text rewrite participates in
    /// encoding.
    ///
    /// # Errors
    ///
    /// Returns `Err` if ETF encoding fails (unsupported term shape) or the
    /// underlying transport write fails. A `+zdbbl` busy crossing is recorded
    /// but does not surface as an error; the caller drains it through
    /// [`Self::take_busy_dist_suspends`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_term(
        &mut self,
        to: &ErlPid,
        msg: &OffHeapTerm,
        from: Option<&DreamPid>,
        priority: bool,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<(), DistError> {
        let etf_msg = dream_to_etf(msg.as_term())?;
        crate::router::trace_pg_payload(&etf_msg, "send_term", to.node().as_str(), to.id());

        // Serialize the trace token as a DREAM Term 5-tuple, then convert to ETF.
        // The sender pid for the token Sender field is the `from` pid (the BEAM
        // process that sent the message); if `from` is absent (non-DFLAG_SEND_SENDER
        // path), we use a stub pid (the token's Sender field is cosmetic -- the
        // receiver installs the token and becomes the new sender for subsequent sends).
        //
        // OTP: `seq_trace_update_serial` sets `SEQ_TRACE_TOKEN_SENDER(p) = p->common.id`
        // before building the control tuple (`dist.c:1611-1615`).
        let etf_token = trace_token
            .map(|token| dream_to_etf(token.as_term()))
            .transpose()?;

        self.send_preencoded_term(to, etf_msg, from, priority, etf_token)
            .await
    }

    /// Send one payload already converted at the node wire boundary.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub async fn send_preencoded_term(
        &mut self,
        to: &ErlPid,
        message: EtfTerm,
        from: Option<&DreamPid>,
        priority: bool,
        trace_token: Option<EtfTerm>,
    ) -> Result<(), DistError> {
        let dist_msg = if priority
            && self.negotiated_flags.contains(DFlag::AltactSig)
            && let Some(from_pid) = from
        {
            DistMessage::AltactSigSend {
                from: from_pid.to_erly(),
                to: erly_erldist::AltactTarget::Pid(to.clone()),
                is_exit: false,
                prio: true,
                payload: message,
                trace_token,
            }
        } else if self.negotiated_flags.contains(DFlag::SendSender)
            && let Some(from_pid) = from
        {
            DistMessage::SendSender {
                from: from_pid.to_erly(),
                to: to.clone(),
                message,
                trace_token,
            }
        } else {
            DistMessage::Send {
                to: to.clone(),
                message,
                trace_token,
            }
        };

        self.dispatch_with_backpressure(dist_msg, from).await
    }

    /// Emit an outbound message frame, applying the `+zdbbl` back-pressure model
    /// appropriate to the transport's flush strategy.
    ///
    /// Both transports use the **accumulating producer**: `enqueue` the frame
    /// WITHOUT flushing, feed its wire size (the pending-bytes delta) into the
    /// watermark via `note_frame_queued`, which records a TRUE park + a monitor
    /// crossing on the busy up-crossing, then do a single NON-BLOCKING
    /// `try_flush` and reconcile the counter to the real pending bytes. A fast
    /// peer drains the frame in that one `try_flush`, so the queue never
    /// accumulates and the sender never parks (zero added latency). A slow peer
    /// leaves bytes queued; the queue STAYS busy across sends and the sender is
    /// suspended off the run queue until the serve-loop backstop drains it.
    ///
    /// Plaintext drains via erly's non-blocking `try_flush` over raw TCP; TLS via
    /// the rustls non-blocking flush (drives rustls' encrypt-then-write pipeline
    /// with a no-op waker, WouldBlock tolerated, residual left queued). The TLS
    /// arm previously flushed synchronously inside `send().await` and could not
    /// suspend a backed-up sender; it now backpressures identically to plaintext.
    ///
    /// OTP's `erts_dsig_send` buffers on `dep->qsize`, suspends the caller, and
    /// fires `monitor_busy_dist_port` on the busy up-crossing, then resumes on
    /// the drain below `+zdbbl / 2`.
    async fn dispatch_with_backpressure(
        &mut self,
        dist_msg: DistMessage,
        from: Option<&DreamPid>,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        // Accumulating producer. The pending-bytes delta is exactly this frame's
        // wire size -- `enqueue` appends it and does not flush.
        let pending_before = self.conn.pending_write_bytes();
        self.conn.enqueue(dist_msg)?;
        let queued_len = self
            .conn
            .pending_write_bytes()
            .saturating_sub(pending_before) as u64;
        self.out_queue.note_frame_queued(from, queued_len);

        // Best-effort immediate drain: a fast peer takes the whole frame here, so
        // it never accumulates. `reconcile_flushed` drains the watermark by
        // however much actually left the buffer and records the resume edge.
        self.conn.try_flush()?;
        self.out_queue
            .reconcile_flushed(self.conn.pending_write_bytes() as u64);
        Ok(())
    }

    /// Emit an outbound CONTROL frame through the accumulating producer.
    ///
    /// The control counterpart of [`Self::dispatch_with_backpressure`]:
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

    /// Send a detached DREAM term to a *registered name* on the peer.
    ///
    /// The named-destination counterpart of [`PeerConnection::send_term`]: the
    /// message is addressed to the process registered as `to_name` on the peer
    /// node, not to a concrete pid. The node coordinator's `broadcast` fan-out
    /// (the cross-node hot-reload seam) routes through this per peer.
    ///
    /// When `trace_token` is `Some`, the sender has an active seq_trace token
    /// represented by its detached 5-tuple `{Flags, Label, Serial, SenderPid,
    /// LastCnt}`, and the wire opcode is
    /// `DOP_REG_SEND_TT` (op 16).  Without a token, the plain `DOP_REG_SEND`
    /// (op 6) opcode is used.  The erly encoder picks the opcode automatically
    /// based on whether `trace_token` is `Some`.
    ///
    /// When `priority` is set and the peer negotiated `DFLAG_ALTACT_SIG`, the
    /// registered name is carried by `DOP_ALTACT_SIG_SEND` with the priority
    /// and name flags. Without that negotiated capability the ordinary
    /// registered-send opcode remains in use.
    ///
    /// # Errors
    ///
    /// Returns `Err` if `to_name` is not a valid atom, ETF encoding fails, or
    /// the underlying transport write fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_reg(
        &mut self,
        to_name: &str,
        from: &DreamPid,
        msg: &OffHeapTerm,
        priority: bool,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<(), DistError> {
        let etf_msg = dream_to_etf(msg)?;
        crate::router::trace_pg_payload(&etf_msg, "send_reg", to_name, 0);
        let name_atom: erly_symbols::Atom = to_name.parse().map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: to_name.to_string(),
            })
        })?;

        // Serialize the trace token as a DREAM Term 5-tuple, then convert to ETF.
        // The sender pid for the token Sender field is the `from` pid (the BEAM
        // process that sent the message).  Only `DOP_REG_SEND_TT` (op 16) uses
        // this; the erly encoder picks the correct opcode automatically.
        //
        // OTP: `erts_dsig_send_msg`'s `is_atom(remote)` arm: when `send_token`,
        // emits `{DOP_REG_SEND_TT, sender, am_Empty, remote, token}`.
        let etf_token = trace_token
            .map(|token| dream_to_etf(token.as_term()))
            .transpose()?;

        // `+zdbbl` back-pressure on the registered-name send path: same model as
        // `send_term`, accumulating producer for plaintext (park on the busy
        // up-crossing) and synchronous flush for TLS.
        let reg_send = if priority && self.negotiated_flags.contains(DFlag::AltactSig) {
            DistMessage::AltactSigSend {
                from: from.to_erly(),
                to: erly_erldist::AltactTarget::Name(name_atom),
                is_exit: false,
                prio: true,
                payload: etf_msg,
                trace_token: etf_token,
            }
        } else {
            DistMessage::RegSend {
                from: from.to_erly(),
                to_name: name_atom,
                message: etf_msg,
                trace_token: etf_token,
            }
        };
        self.dispatch_with_backpressure(reg_send, Some(from)).await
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

    /// Send a `DOP_SPAWN_REPLY` back to a remote node that issued a spawn request.
    ///
    /// Called by the daemon after the scheduler processes a `DistEvent::SpawnRequest`
    /// and parks a `PendingDistSpawnReply`. This sends the wire-level reply.
    ///
    /// `link_setup` / `monitor_setup` encode the reply flags (bit 0 / bit 1):
    /// the requesting peer reads them to learn whether the link and/or monitor
    /// it asked for were established. The matching connection-level
    /// `dist_links` / `dist_monitors` entries are inserted by the daemon caller
    /// (`DreamNode::send_spawn_reply`) before this sends.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the wire send fails.
    ///
    /// # Panics
    ///
    /// Never in practice: when `result_pid` is `None`, `error_reason` is
    /// parsed as an atom and, if that fails (only when it exceeds OTP's
    /// 255-character atom cap), falls back to the literal `error` atom via
    /// `expect("error")`; `b"error"` is valid UTF-8, so that fallback always
    /// succeeds.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub async fn send_spawn_reply(
        &mut self,
        to: &ErlPid,
        request_ref: erly_symbols::Ref,
        result_pid: Option<DreamPid>,
        error_reason: &str,
        link_setup: bool,
        monitor_setup: bool,
    ) -> Result<(), DistError> {
        self.ensure_routable()?;
        // Bit 0 (link) per `dist.h:185` ERTS_DIST_SPAWN_FLAG_LINK, bit 1
        // (monitor) per `dist.h:186` ERTS_DIST_SPAWN_FLAG_MONITOR. Mirrors the
        // single-peer `route_events` reply encoding in `router.rs`
        // (`u64::from(link_setup) | (u64::from(monitor_setup) << 1)`).
        let flags_raw: u64 = u64::from(link_setup) | (u64::from(monitor_setup) << 1);
        let result = match result_pid {
            Some(pid) => erly_erldist::SpawnResult::Spawned(pid.to_erly()),
            None => {
                let atom: erly_symbols::Atom = error_reason
                    .parse()
                    .unwrap_or_else(|_| erly_symbols::Atom::from_utf8(b"error").expect("error"));
                erly_erldist::SpawnResult::Error(atom)
            }
        };
        self.dispatch_control(DistMessage::SpawnReply {
            request_id: request_ref,
            to: to.clone(),
            flags: erly_erldist::SpawnReplyFlags::from_raw(flags_raw),
            result,
            trace_token: None,
        })?;
        Ok(())
    }

    /// Send a `DOP_SPAWN_REQUEST` to this peer.
    ///
    /// Encodes the spawn request for a remote-node spawn via
    /// `erts_internal:dist_spawn_request/4`. The calling process blocks on
    /// `receive` waiting for `{spawn_reply, Ref, ok, Pid}` delivered by the
    /// incoming `DOP_SPAWN_REPLY` handler.
    ///
    /// `DFLAG_SPAWN` must be negotiated; returns `Ok(false)` when it is not
    /// (the caller should deliver an immediate `notsup` reply).
    ///
    /// # Errors
    ///
    /// Returns `Err` if `module` or `function` is not a valid atom, ETF
    /// encoding fails, or the wire send fails. Returns `Ok(false)` (no error)
    /// when the peer did not negotiate `DFLAG_SPAWN`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub async fn send_spawn_request(
        &mut self,
        from: &DreamPid,
        group_leader: &DreamPid,
        module: &str,
        function: &str,
        arity: u32,
        args: &Term,
        request_ref: DreamRef,
        options: &Term,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        if !self.negotiated_flags.contains(DFlag::Spawn) {
            return Ok(false);
        }

        let module_atom: erly_symbols::Atom = module.parse().map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: module.to_string(),
            })
        })?;
        let function_atom: erly_symbols::Atom = function.parse().map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: function.to_string(),
            })
        })?;

        let etf_args = dream_to_etf(args)?;
        let from_resolved = from.to_erly();
        let gl_resolved = group_leader.to_erly();

        self.dispatch_control(DistMessage::SpawnRequest {
            request_id: request_ref.to_erly(),
            from: from_resolved,
            group_leader: gl_resolved,
            module: module_atom,
            function: function_atom,
            arity,
            arg_list: etf_args,
            // The option list the BIF already reduced: OTP emits the
            // rebuilt list as the SPAWN_REQUEST control tuple's OptList
            // (`dist.c:6062`) -- the initiator-local forms stripped, a
            // valid `{link,_}` / `{monitor,_}` collapsed to the bare atom,
            // and everything else forwarded untouched. Nothing is
            // reconstructed here from a set of options this crate happens
            // to model: an option the peer understands and we do not must
            // still reach it verbatim.
            options: spawn_options_from_term(options)?.into(),
            trace_token: None,
        })?;
        Ok(true)
    }

    /// Send a detached DREAM term to a remote process alias.
    ///
    /// Used when a BEAM process on this node does `Alias ! Msg` and `Alias` is a
    /// ref minted on a remote node (its `node()` field names the peer). The peer's
    /// dist receive handler looks the alias up in its local `alias_table` and
    /// delivers to the owning pid. If the alias has been deregistered the peer
    /// silently drops the message (OTP semantics: expired alias = no-op).
    ///
    /// Returns `Ok(false)` and no wire send when `DFLAG_ALIAS` was not negotiated
    /// with this peer (caller should treat the send as a silently-dropped
    /// no-connection delivery, not an error).
    ///
    /// # EEP-76 priority
    ///
    /// When the peer negotiated `DFLAG_ALTACT_SIG`, OTP uses
    /// `DOP_ALTACT_SIG_SEND` (op 37) for every alias target. The
    /// `ERTS_DOP_ALTACT_SIG_FLG_PRIO` bit reflects the `erlang:send/3
    /// [priority]` option; `ERTS_DOP_ALTACT_SIG_FLG_ALIAS` is present for both
    /// priority and ordinary alias sends. Without `DFLAG_ALTACT_SIG`, a peer
    /// that negotiated `DFLAG_ALIAS` receives the legacy `DOP_ALIAS_SEND`; that
    /// form cannot carry priority, so the priority bit is dropped.
    ///
    /// # Seq-trace token
    ///
    /// `trace_token` is the sender's active token as its detached 5-tuple
    /// `{Flags, Label, Serial, SenderPid, LastCnt}`, already serial-updated for
    /// the send. `erts_dsig_send_msg` computes `send_token` once and uses it
    /// for whichever wire form it selected: `DOP_ALIAS_SEND_TT` (op 34) in
    /// place of `DOP_ALIAS_SEND` (op 33), or `ERTS_DOP_ALTACT_SIG_FLG_TOKEN`
    /// plus a fifth control-tuple element on the op-37 form. Both carry the
    /// same token, and `None` selects the tokenless opcode.
    ///
    /// # Errors
    ///
    /// Returns `Err` if ETF encoding fails or the wire send fails. Returns
    /// `Ok(false)` (no error) when the peer negotiated neither
    /// `DFLAG_ALTACT_SIG` nor `DFLAG_ALIAS`: there is no wire form for the
    /// send, matching OTP's silent-drop semantics for an alias send to a
    /// peer that does not understand aliases.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_alias(
        &mut self,
        alias: ErlRef,
        msg: &OffHeapTerm,
        from: &DreamPid,
        priority: bool,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        // Choose the wire form BEFORE any encode work: a peer that negotiated
        // neither the relevant DFLAG is a silent drop with no ETF encoding.
        let form = choose_alias_send_form(self.negotiated_flags);
        if form == AliasSendForm::Drop {
            return Ok(false);
        }

        let etf_msg = dream_to_etf(msg.as_term())?;
        // `erts_dsig_send_msg` computes `send_token` once and lets it pick
        // `DOP_ALIAS_SEND_TT` over `DOP_ALIAS_SEND`, or set
        // `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` on the op-37 form. Both wire forms
        // below therefore read the same `Option`.
        let etf_token = trace_token
            .map(|token| dream_to_etf(token.as_term()))
            .transpose()?;

        self.send_preencoded_alias(alias, etf_msg, from, priority, etf_token)
            .await
    }

    /// Send one alias payload converted at the node wire boundary.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub async fn send_preencoded_alias(
        &mut self,
        alias: ErlRef,
        message: EtfTerm,
        from: &DreamPid,
        priority: bool,
        trace_token: Option<EtfTerm>,
    ) -> Result<bool, DistError> {
        self.ensure_routable()?;
        let form = choose_alias_send_form(self.negotiated_flags);
        if form == AliasSendForm::Drop {
            return Ok(false);
        }
        let from_resolved = from.to_erly();
        let wire = match form {
            // OTP 28+ alias send: DOP_ALTACT_SIG_SEND with FLG_ALIAS and the
            // caller's raw priority bit (dist.c:1642-1655).
            AliasSendForm::Altact => DistMessage::AltactSigSend {
                from: from_resolved,
                to: AltactTarget::Alias(alias),
                is_exit: false,
                prio: priority,
                payload: message,
                trace_token,
            },
            // Ordinary alias send: DOP_ALIAS_SEND (dist.c:1675-1681).
            AliasSendForm::Alias => DistMessage::AliasSend {
                from: from_resolved,
                alias,
                message,
                trace_token,
            },
            AliasSendForm::Drop => unreachable!("Drop handled above"),
        };

        // `+zdbbl` back-pressure on the alias send path, through the same
        // accumulating producer `send_term` uses: a frame that crosses the busy
        // limit records a busy_dist_port suspend AND a true park for `from`.
        // This is an ordinary message with a live sender to suspend, so it goes
        // through `dispatch_with_backpressure` rather than the no-suspend
        // control path -- and, like every other outbound frame, it must not
        // block the node on a peer that has stopped reading.
        self.dispatch_with_backpressure(wire, Some(from)).await?;
        Ok(true)
    }
}

/// The wire form an outbound remote-alias send takes, decided from the EEP-76
/// `[priority]` option and the peer's negotiated distribution flags.
///
/// Pure decision seam for [`PeerConnection::send_alias`] so the OTP encode
/// choice is unit-testable without a live transport.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AliasSendForm {
    /// `DOP_ALTACT_SIG_SEND` (op 37) with `FLG_ALIAS` and the caller's priority
    /// bit: every alias send to a peer that negotiated `DFLAG_ALTACT_SIG`.
    Altact,
    /// `DOP_ALIAS_SEND` (op 33): an ordinary alias send (also the fallback for a
    /// `[priority]` send whose peer lacks `DFLAG_ALTACT_SIG`. The priority bit
    /// has no legacy wire form and is dropped, matching OTP).
    Alias,
    /// No wire form: the peer negotiated neither `DFLAG_ALTACT_SIG` nor
    /// `DFLAG_ALIAS`. Silent drop (`Ok(false)`).
    Drop,
}

/// Decide the outbound alias-send wire form. Mirrors OTP `erts_dsig_send_msg`:
/// `(prio || is_external_ref) && DFLAG_ALTACT_SIG` selects
/// `DOP_ALTACT_SIG_SEND`; otherwise an external ref uses `DOP_ALIAS_SEND`. The
/// `prio` bit is the raw `[priority]` option; the sending node cannot verify
/// the remote alias is an active priority alias, so the receiver downgrades it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn choose_alias_send_form(flags: DFlags) -> AliasSendForm {
    if flags.contains(DFlag::AltactSig) {
        AliasSendForm::Altact
    } else if flags.contains(DFlag::Alias) {
        AliasSendForm::Alias
    } else {
        AliasSendForm::Drop
    }
}

/// Build the outbound `exit/2` control message, selecting the
/// `DFLAG_EXIT_PAYLOAD` wire variant.
///
/// Pure decision seam for [`PeerConnection::send_exit2`] (mirroring
/// [`choose_alias_send_form`]) so the OTP encode choice is unit-testable without
/// a live transport. When `exit_payload` is set the message is the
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

/// Late binding for the authentication cookie presented to a dialled peer.
///
/// OTP's `net_kernel` asks `auth:get_cookie(Node)` immediately before every
/// outgoing handshake, so `erlang:set_cookie/{1,2}` takes effect on the *next*
/// connection without restarting distribution. A [`DistClient`] on its own
/// knows only the cookie it was constructed with; installing a resolver with
/// [`DistClient::with_cookie_resolver`] gives it the same late binding.
///
/// Returning `None` means "no opinion" and falls back to the construction
/// cookie, which is what a node whose cookie was never changed programmatically
/// always does.
pub trait DistCookieResolver: Send + Sync {
    /// The cookie to authenticate with when dialling `peer_node`, or `None` to
    /// use the cookie the client was constructed with.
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
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::ProcessTable;
/// use dreamvm_distribution::client::DistClient;
/// use erly_symbols::NodeName;
///
/// # async fn example() {
/// let atom_table = Arc::new(AtomTable::default());
/// let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
/// let mut client = DistClient::new(
///     "dream@localhost",
///     "secretcookie",
///     Arc::clone(&atom_table),
/// ).expect("valid node name");
///
/// // Connect to a peer BEAM node.
/// let peer = NodeName::parse("peer@localhost").unwrap();
/// client.connect(&peer).await.unwrap();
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
    /// Active connections, keyed by canonical peer node identity.
    connections: HashMap<NodeName, PeerConnection>,
    /// Shared atom table for ETF <-> DREAM term conversion.
    atom_table: Arc<AtomTable>,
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
    /// secret for dist authentication. The `atom_table` is shared with the
    /// resident runtime and any standalone ProcessTable reference backend.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-dial syntax failure; no connection was attempted.
    pub fn new(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, DistError> {
        Self::with_epmd(
            local_node,
            cookie,
            atom_table,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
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
        atom_table: Arc<AtomTable>,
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
            connections: HashMap::new(),
            atom_table,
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
    pub fn dynamic(
        host: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, DistError> {
        Self::dynamic_with_epmd(
            host,
            cookie,
            atom_table,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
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
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let local_node = format!("undefined@{host}");
        let mut client = Self::with_epmd(&local_node, cookie, atom_table, epmd_addr)?;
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
        match self.cookie_resolver.as_ref().and_then(|r| {
            let resolved = r.cookie_for(peer_node);
            // An empty cookie is not a cookie; erly rejects it at handshake
            // construction. Treat it as "no opinion" so a half-initialised
            // store cannot make a working node undialable.
            resolved.filter(|c| !c.is_empty())
        }) {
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
    /// this client dials. Also updates every already-open connection so a live
    /// `erlang:system_flag(dist_buf_busy_limit, N)` takes effect immediately.
    pub fn set_dist_buf_busy_limit(&mut self, limit: u64) {
        self.dist_buf_busy_limit = limit;
        for peer in self.connections.values() {
            peer.set_dist_buf_busy_limit(limit);
        }
    }

    /// Enable TLS for outbound distribution connections.
    ///
    /// After this, [`connect`](Self::connect) / [`connect_peer`](Self::connect_peer)
    /// dial the peer over a TLS-wrapped socket (mutual-TLS node auth per the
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

    /// Connect to the named remote node.
    ///
    /// Performs:
    /// 1. EPMD `port_please` lookup via `erly-epmd-tokio`.
    /// 2. TCP connect + dist handshake via `erly-erldist-tokio`.
    /// 3. Stores the connection in the registry for subsequent sends.
    ///
    /// If a connection already exists, it is replaced (the old socket is closed).
    ///
    /// # Errors
    ///
    /// Returns `Err` if the EPMD lookup, TCP connect, or distribution handshake
    /// fails. A cookie mismatch surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`.
    pub async fn connect(&mut self, peer_node: &NodeName) -> Result<(), DistError> {
        let peer = self.connect_peer(peer_node).await?;
        self.connections.insert(peer_node.clone(), peer);
        Ok(())
    }

    /// Dial the named remote node and return the established connection.
    ///
    /// The connection-producing half of [`DistClient::connect`]: it performs the
    /// EPMD lookup + initiator handshake and hands back the [`PeerConnection`]
    /// *without* storing it in this client's own map. The node coordinator
    /// uses this to fold an outbound peer into its unified multi-peer pool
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

    /// Send a DREAM `Term` message to a remote pid.
    ///
    /// Encodes the `msg` to ETF, wraps it in a `DOP_SEND` (or `DOP_SEND_SENDER`)
    /// control message, and flushes it over the connection to the peer node that
    /// owns `to`.
    ///
    /// Local identities carry their source VM domain and project its current
    /// wire identity during ETF conversion. A standalone client that receives
    /// only External values performs no locality inference.
    ///
    /// # Errors
    ///
    /// Returns [`DistError::NoConnection`] when no active connection is
    /// registered for `to.node()`. Returns `Err` if ETF encoding or the wire
    /// send fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send(
        &mut self,
        to: &ErlPid,
        msg: &OffHeapTerm,
        from: Option<&DreamPid>,
    ) -> Result<(), DistError> {
        let node = NodeName::parse(to.node().as_str()).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: to.node().as_str().to_owned(),
            })
        })?;
        let peer = self
            .connections
            .get_mut(&node)
            .ok_or_else(|| DistError::NoConnection { node: node.clone() })?;

        peer.send_term(to, msg, from, false, None).await
    }

    /// Poll all active connections for incoming messages and route them.
    ///
    /// Calls `DistConnection::poll()` on each active connection, collects
    /// decoded messages into retained DREAM events, and applies them to the
    /// supplied standalone ProcessTable reference backend.
    ///
    /// Returns the number of messages routed (useful for testing).
    ///
    /// # Note on connection closure
    ///
    /// When a `DistEvent::Closed` is received, the connection is removed from
    /// the registry. Reconnect policy belongs to the node coordinator.
    ///
    /// # Errors
    ///
    /// Returns `DistError::DynamicNameAdoptionPending` if any polled
    /// connection is a quarantined NameMe dial still awaiting identity
    /// adoption. Otherwise propagates the first non-close error any polled
    /// connection's [`PeerConnection::poll`] raises (a transport read
    /// failure, or an identity/control-field error while routing an event);
    /// the remaining connections in this cycle are left unpolled when that
    /// happens. A peer closing cleanly is not an error: it is removed from
    /// the registry and excluded from the routed count.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn poll_all(&mut self, proc_table: &mut ProcessTable) -> Result<usize, DistError> {
        let mut routed = 0usize;
        let mut closed_nodes: Vec<NodeName> = Vec::new();

        // Collect node names first to avoid borrowing issues.
        let node_names: Vec<NodeName> = self.connections.keys().cloned().collect();

        for node in node_names {
            if let Some(peer) = self.connections.get_mut(&node) {
                match poll_peer(peer, proc_table, &self.atom_table).await? {
                    Some(n) => routed += n,
                    None => closed_nodes.push(node.clone()),
                }
            }
        }

        for node in closed_nodes {
            self.connections.remove(&node);
        }

        Ok(routed)
    }

    /// Returns `true` if there is an active connection to the given node.
    pub fn is_connected(&self, node: &NodeName) -> bool {
        self.connections.contains_key(node)
    }

    /// The number of active peer connections.
    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// The local node's name.
    pub fn local_node_name(&self) -> &NodeName {
        &self.identity.node_name
    }

    /// The local creation advertised by this client.
    pub fn local_creation(&self) -> u32 {
        self.identity.creation()
    }

    /// Gracefully close the connection to the named peer.
    ///
    /// If no connection exists, this is a no-op.
    pub async fn disconnect(&mut self, peer_node: &NodeName) {
        if let Some(peer) = self.connections.remove(peer_node) {
            let _ = peer.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A linked or monitoring process cannot tell one connection-loss cause
    /// from another: OTP's teardown hardcodes `noconnection` for both signal
    /// kinds (`dist.c` `monitor_connection_down` /
    /// `erts_proc_sig_send_link_exit_noconnection`). The cause reaches only
    /// `monitor_nodes` subscribers, through the `nodedown_reason` info-field.
    #[test]
    fn every_node_down_cause_exits_links_and_monitors_with_noconnection() {
        for cause in [
            NodeDownCause::ConnectionClosed,
            NodeDownCause::NetTickTimeout,
            NodeDownCause::SendNetTickFailed,
            NodeDownCause::BadFrame,
        ] {
            assert_eq!(
                cause.exit_reason_atom(),
                "noconnection",
                "{cause:?} must not leak its cause into a link/monitor exit reason"
            );
        }
    }

    fn dynamic_identity_owner() -> (VmIdentityDomain, VmIdentityIncarnationToken) {
        let domain = VmIdentityDomain::new();
        let owner = domain
            .begin_distribution_incarnation()
            .expect("fresh domain reserves a dynamic incarnation");
        (domain, owner)
    }

    fn distributed_identity(node: &str, creation: u32) -> VmIdentityDomain {
        let domain = VmIdentityDomain::new();
        let owner = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(NodeName::parse(node).unwrap(), creation).unwrap();
        domain
            .activate_distribution(&owner, &mut reservation)
            .unwrap();
        domain
    }

    #[test]
    fn net_ticktime_builder_changes_future_connection_configuration() {
        let client = DistClient::new("client@localhost", "cookie", Arc::new(AtomTable::default()))
            .expect("valid client identity");
        assert_eq!(client.net_ticktime, std::time::Duration::from_secs(60));

        let client = client.with_net_ticktime(std::time::Duration::from_secs(7));
        assert_eq!(client.net_ticktime, std::time::Duration::from_secs(7));
    }

    /// A peer that connects and then stops reading must not be able to stop
    /// this node or consume a refused selected FIFO head.
    ///
    /// The DATA path already contains such a peer: `dispatch_with_backpressure`
    /// enqueues the frame, does one NON-BLOCKING `try_flush`, and leaves the
    /// residual queued behind the `+zdbbl` watermark, suspending the sending
    /// BEAM process rather than the node. Every CONTROL signal
    /// (`DOP_LINK`, `DOP_UNLINK_ID`, `DOP_EXIT2`, `DOP_MONITOR_P`,
    /// `DOP_SPAWN_REQUEST`, ...) instead awaited `conn.send`, which is
    /// `write_all` on the socket -- erly's own doc for it says "a slow peer
    /// stalls the sending task". The node coordinator awaits those flushes
    /// serially on the task that also drives the scheduler
    /// (`drive_scheduler_once_with_read_window`), so one stalled peer stopped
    /// every BEAM process on the node, not just the linker.
    ///
    /// OTP does not have this asymmetry: `erts_dsig_send_link` ->
    /// `dsig_send_ctl` -> `erts_dsig_send` reaches
    /// `ERTS_DSIG_SEND_PHASE_SEND`, which enqueues onto `dep->out_queue` under
    /// the same `qsize` / `ERTS_DE_QFLG_BUSY` accounting the data path uses and
    /// never writes the socket synchronously
    /// (`erts/emulator/beam/dist.c`, OTP 29.0.5).
    #[tokio::test]
    async fn a_stalled_peer_preserves_the_nonblocking_output_contract() {
        let (mut peer, stalled_server) = connected_test_peer().await;
        // The peer stays connected and never reads. Holding the connection
        // without polling it is what a real stalled peer looks like: the socket
        // is alive, so writes are accepted until the receive window and the
        // local send buffer are both full, and then they block forever.
        let _stalled_server = stalled_server;

        let remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 22, 0, 0);
        let local = ErlPid::new("client@127.0.0.1".parse().unwrap(), 11, 0, 0);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let payload = OffHeapTerm::detach(&Term::binary(vec![0x5a; 256 * 1024]));
        // Fill the socket through the DATA path, which is already non-blocking,
        // until bytes genuinely accumulate. Without this the control send below
        // would find a writable socket and pass whether or not it blocks.
        let mut queued = 0;
        for _ in 0..64 {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                peer.send_term(&remote, &payload, None, false, None)
                    .await
                    .expect("the accumulating data path must not fail on a stalled peer");
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                use erly_erldist::PreencodedEtfTerm;

                // The prepared transport enforces its bounded pending-write
                // budget before installation. Leave enough of that budget for
                // the following FIFO head while still accumulating until
                // the peer socket is observably backed up.
                let payload_len = 64_u32 * 1024;
                let mut payload = Vec::with_capacity(payload_len as usize + 5);
                payload.push(109);
                payload.extend_from_slice(&payload_len.to_be_bytes());
                payload.resize(payload_len as usize + 5, 0x5a);
                let payload = PreencodedEtfTerm::try_from_chunks(vec![payload.into_boxed_slice()])
                    .expect("one valid BINARY_EXT body");
                let frame = peer
                    .prepare_selected_preencoded_send(PreparedDistSend::new(
                        local.clone(),
                        PreparedDistSendTarget::Pid {
                            pid: remote.clone(),
                            priority: false,
                        },
                        None,
                        payload,
                    ))
                    .expect("the selected payload frames within the peer budget");
                peer.commit_selected_prepared_send(frame, None, || {
                    Ok::<_, core::convert::Infallible>(())
                })
                .expect("the accumulating selected path must not fail on a stalled peer");
            }
            queued = peer.pending_write_bytes();
            if queued > 0 {
                break;
            }
        }
        assert!(
            queued > 0,
            "the probe must genuinely back the peer's socket up before it can \
             prove anything about a later output attempt"
        );

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            // The control signal itself. `write_all` on a full socket never
            // returns, so a timeout is the honest discriminator here rather
            // than a flake risk: the accumulating path does no I/O wait at all
            // once the socket is full.
            let sent = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                peer.send_link(
                    &DreamPid::external(local.clone()),
                    &DreamPid::external(remote.clone()),
                ),
            )
            .await;
            match sent {
                Ok(result) => result.expect("queuing a control signal must succeed"),
                Err(_) => panic!(
                    "a stalled peer blocked a DOP_LINK for 10 s; the node coordinator \
                     awaits this on the same task that drives the scheduler, so every \
                     BEAM process on the node is stopped for as long as it lasts"
                ),
            }

            assert!(
                peer.pending_write_bytes() > queued,
                "the control frame must accumulate in the write buffer like a data \
                 frame, not disappear"
            );
        }

        #[cfg(feature = "term-heap-kernel-migration")]
        {
            use erly_erldist::{PreencodedEtfTerm, PreparedFrameAdmissionFailureKind};

            let payload = PreencodedEtfTerm::try_from_chunks(vec![vec![97, 7].into_boxed_slice()])
                .expect("one valid SMALL_INTEGER_EXT body");
            let frame = peer
                .prepare_selected_preencoded_send(PreparedDistSend::new(
                    local,
                    PreparedDistSendTarget::Pid {
                        pid: remote,
                        priority: false,
                    },
                    None,
                    payload,
                ))
                .expect("the selected retry head frames within the peer budget");
            let frame_len = frame.remaining_len();
            let mut published = false;
            let failure = peer
                .commit_selected_prepared_send(frame, None, || {
                    published = true;
                    Ok::<_, core::convert::Infallible>(())
                })
                .expect_err("older bytes must retain the selected FIFO head");
            let SelectedPreparedSendCommitFailure::Precommit(
                PreparedFrameCommitFailure::Admission(failure),
            ) = failure
            else {
                panic!("the stalled peer must reject before publication")
            };
            let (kind, frame) = failure.into_parts();
            assert_eq!(
                kind,
                PreparedFrameAdmissionFailureKind::QueueBusy {
                    pending_bytes: queued,
                }
            );
            assert_eq!(frame.remaining_len(), frame_len, "exact head returned");
            assert!(!published, "queue refusal cannot publish caller state");
            assert_eq!(
                peer.pending_write_bytes(),
                queued,
                "queue refusal cannot mutate older output"
            );
        }
    }

    async fn connected_test_peer() -> (PeerConnection, erly_erldist_tokio::DistConnection) {
        use std::net::SocketAddr;
        use std::time::Duration;

        use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

        const COOKIE: &str = "monitor-recipient-test";
        let server_name = NodeName::parse("server@127.0.0.1").expect("valid server name");
        let client_name = NodeName::parse("client@127.0.0.1").expect("valid client name");
        let server_id = HandshakeIdentity::new(
            server_name.clone(),
            2,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &server_id,
            COOKIE,
            "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .expect("bind test distribution listener");
        let address = listener.local_addr();

        let client_id =
            HandshakeIdentity::new(client_name, 1, HandshakeRole::Initiator, DFlags::default());
        let connect = tokio::spawn(async move {
            connect_at(
                address,
                &client_id,
                &server_name,
                COOKIE,
                &ConnectOptions {
                    connect_timeout: Duration::from_secs(5),
                    handshake_timeout: Duration::from_secs(5),
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("connect test distribution peer")
        });
        let server_connection = listener
            .accept()
            .await
            .expect("accept test distribution peer");
        let client_connection = connect.await.expect("client connect task");
        let peer = PeerConnection::assemble(
            client_connection.into(),
            2,
            1,
            Some("client@127.0.0.1".parse().unwrap()),
            DFlags::default(),
            crate::DEFAULT_DIST_BUF_BUSY_LIMIT,
        );
        (peer, server_connection)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    async fn next_test_message(connection: &mut erly_erldist_tokio::DistConnection) -> DistMessage {
        use std::time::Duration;

        for _ in 0..8 {
            for event in connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll selected owned exit")
            {
                if let DistEvent::Message(message) = event {
                    return *message;
                }
            }
        }
        panic!("selected owned exit did not reach the peer");
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[tokio::test]
    async fn selected_owned_exit2_preserves_payload_alias_and_priority_forms() {
        let (mut peer, mut remote) = connected_test_peer().await;
        let local_node = Atom::known("client@127.0.0.1");
        let remote_node = Atom::known("server@127.0.0.1");
        let from = DreamPid::external(ErlPid::new(local_node, 71, 0, 1));
        let target = DreamPid::external(ErlPid::new(remote_node.clone(), 72, 0, 2));
        let alias = DreamRef::external(ErlRef::new(remote_node, 2, &[73, 79]).unwrap());

        peer.send_exit2_owned(
            &from,
            &target,
            OwnedTerm::portable_atom(Atom::known("payload_reason")),
        )
        .await
        .unwrap();
        assert!(matches!(
            next_test_message(&mut remote).await,
            DistMessage::PayloadExit2 {
                from: wire_from,
                to: wire_to,
                reason: EtfTerm::Atom(ref atom),
                trace_token: None,
            } if wire_from == from.to_erly()
                && wire_to == target.to_erly()
                && atom.as_str() == "payload_reason"
        ));

        assert!(
            peer.send_exit2_alias_owned(
                &from,
                &alias,
                OwnedTerm::portable_atom(Atom::known("priority_reason")),
                true,
            )
            .await
            .unwrap()
        );
        assert!(matches!(
            next_test_message(&mut remote).await,
            DistMessage::AltactSigSend {
                from: wire_from,
                to: AltactTarget::Alias(wire_alias),
                is_exit: true,
                prio: true,
                payload: EtfTerm::Atom(ref atom),
                trace_token: None,
            } if wire_from == from.to_erly()
                && wire_alias == alias.to_erly()
                && atom.as_str() == "priority_reason"
        ));

        peer.negotiated_flags = peer
            .negotiated_flags
            .clear(DFlag::ExitPayload)
            .clear(DFlag::AltactSig);
        peer.send_exit2_owned(
            &from,
            &target,
            OwnedTerm::portable_atom(Atom::known("legacy_reason")),
        )
        .await
        .unwrap();
        assert!(matches!(
            next_test_message(&mut remote).await,
            DistMessage::Exit2 {
                from: wire_from,
                to: wire_to,
                reason: EtfTerm::Atom(ref atom),
                trace_token: None,
            } if wire_from == from.to_erly()
                && wire_to == target.to_erly()
                && atom.as_str() == "legacy_reason"
        ));

        assert!(
            !peer
                .send_exit2_alias_owned(
                    &from,
                    &alias,
                    OwnedTerm::portable_atom(Atom::known("dropped_reason")),
                    true,
                )
                .await
                .unwrap()
        );
        let events = remote
            .poll_with_timeout(std::time::Duration::from_millis(250))
            .await
            .unwrap();
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, DistEvent::Message(_))),
            "a peer without AltactSig has no alias-exit wire form"
        );
    }

    #[tokio::test]
    async fn standalone_client_releases_its_exact_peer_pair_on_disconnect() {
        use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

        let peer_node = NodeName::parse("lease-server@127.0.0.1").unwrap();
        let local_node = NodeName::parse("lease-client@127.0.0.1").unwrap();
        let peer_identity = HandshakeIdentity::new(
            peer_node.clone(),
            52,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &peer_identity,
            "peer-lease-test",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .unwrap();
        let address = listener.local_addr();
        let dial = tokio::spawn({
            let peer_node = peer_node.clone();
            async move {
                let local_identity = HandshakeIdentity::new(
                    local_node,
                    51,
                    HandshakeRole::Initiator,
                    DFlags::default(),
                );
                connect_at(
                    address,
                    &local_identity,
                    &peer_node,
                    "peer-lease-test",
                    &ConnectOptions::default(),
                )
                .await
                .unwrap()
            }
        });
        let server_connection = listener.accept().await.unwrap();
        let client_connection = dial.await.unwrap();
        let peer = PeerConnection::assemble(
            client_connection.into(),
            52,
            51,
            Some("lease-client@127.0.0.1".parse().unwrap()),
            DFlags::default(),
            crate::DEFAULT_DIST_BUF_BUSY_LIMIT,
        );
        let mut client = DistClient::new(
            "lease-client@127.0.0.1",
            "peer-lease-test",
            Arc::new(AtomTable::default()),
        )
        .unwrap();
        client.connections.insert(peer_node.clone(), peer);

        assert!(NodeIdentityReservation::exact(peer_node.clone(), 52).is_err());
        client.disconnect(&peer_node).await;
        assert!(NodeIdentityReservation::exact(peer_node, 52).is_ok());
        drop(server_connection);
    }

    #[tokio::test]
    async fn standalone_dynamic_client_rejects_before_opening_a_transport() {
        let client = DistClient::dynamic(
            "127.0.0.1",
            "standalone-dynamic",
            Arc::new(AtomTable::default()),
        )
        .unwrap();
        let peer = NodeName::parse("unreachable@127.0.0.1").unwrap();
        let unused_address = "127.0.0.1:1".parse().unwrap();

        assert!(matches!(
            client.connect_peer_at(&peer, unused_address).await,
            Err(DistError::DynamicNameAdoptionOwnerRequired)
        ));
    }

    #[tokio::test]
    async fn dynamic_peer_retains_its_pending_local_reservation_until_adoption_or_drop() {
        use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

        const COOKIE: &str = "dynamic-pending-reservation";
        let assigned = NodeName::parse("pending-assigned@127.0.0.1").unwrap();
        let peer_node = NodeName::parse("pending-assigner@127.0.0.1").unwrap();
        let peer_identity = HandshakeIdentity::new(
            peer_node.clone(),
            61,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &peer_identity,
            COOKIE,
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions {
                dynamic_name_assigner: Some(Arc::new({
                    let assigned = assigned.clone();
                    move |_| Some((assigned.clone(), 62))
                })),
                ..AcceptOptions::default()
            },
        )
        .await
        .unwrap();
        let address = listener.local_addr();
        let atom_table = Arc::new(AtomTable::default());
        let client = DistClient::dynamic("127.0.0.1", COOKIE, Arc::clone(&atom_table)).unwrap();
        let (domain, owner) = dynamic_identity_owner();

        let (accepted, connected) = tokio::join!(
            listener.accept(),
            client.connect_peer_at_for_adoption(&peer_node, address, &owner),
        );
        let server_connection = accepted.unwrap();
        let mut peer = connected.unwrap();

        let pending = peer
            .pending_local_identity()
            .expect("dynamic peer retains the assigned identity until adoption");
        assert_eq!(pending.node(), &assigned);
        assert_eq!(pending.creation(), 62);
        assert!(NodeIdentityReservation::exact(assigned.clone(), 62).is_err());
        assert!(matches!(
            peer.backstop_flush(),
            Err(DistError::DynamicNameAdoptionPending)
        ));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert!(matches!(
            peer.route_events(
                Vec::new(),
                &mut ProcessTable::new(Arc::clone(&atom_table)),
                &atom_table
            )
            .await,
            Err(DistError::DynamicNameAdoptionPending)
        ));
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let (inbox, _receiver) = DistInbox::new_in_domain(VmIdentityDomain::new());
            assert!(matches!(
                peer.route_events_to_inbox(Vec::new(), &inbox, &atom_table)
                    .await,
                Err(DistError::DynamicNameAdoptionPending)
            ));
        }

        peer.set_dist_buf_busy_limit(17);
        assert_eq!(
            peer.activate_pending_local_identity(&domain, &owner)
                .expect("the retained NameMe reservation commits"),
            Some(VmWireIdentity::new(assigned.clone(), 62))
        );
        assert!(peer.pending_local_identity().is_none());
        assert_eq!(
            peer.out_queue.shared().limit(),
            17,
            "activation preserves a limit changed while the peer was quarantined"
        );

        let sender = domain.mint_pid(1, 0).expect("active local sender");
        peer.out_queue.note_frame_queued(Some(&sender), 17);
        let suspends = peer.take_busy_dist_suspends();
        assert_eq!(suspends.len(), 1);
        assert_eq!(
            suspends[0].1.local_parts(&domain),
            Some(61),
            "the post-commit dist port retains exact VM provenance"
        );

        drop(peer);
        domain
            .finish_distribution_stop(owner)
            .expect("test owner releases the adopted identity");
        assert!(NodeIdentityReservation::exact(assigned, 62).is_ok());
        drop(server_connection);
    }

    #[tokio::test]
    async fn dynamic_collision_rejects_before_challenge_reply_and_preserves_the_live_pair() {
        use erly_erldist_tokio::{AcceptOptions, DistTokioError, bind_without_epmd};

        const COOKIE: &str = "dynamic-collision-rejection";
        let assigned = NodeName::parse("collision-assigned@127.0.0.1").unwrap();
        let peer_node = NodeName::parse("collision-assigner@127.0.0.1").unwrap();
        let blocker = ExternalNodeLease::acquire(assigned.clone(), 72);
        let peer_identity = HandshakeIdentity::new(
            peer_node.clone(),
            71,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &peer_identity,
            COOKIE,
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions {
                dynamic_name_assigner: Some(Arc::new({
                    let assigned = assigned.clone();
                    move |_| Some((assigned.clone(), 72))
                })),
                ..AcceptOptions::default()
            },
        )
        .await
        .unwrap();
        let address = listener.local_addr();
        let client =
            DistClient::dynamic("127.0.0.1", COOKIE, Arc::new(AtomTable::default())).unwrap();
        let (_domain, owner) = dynamic_identity_owner();

        let (accepted, connected) = tokio::join!(
            listener.accept_with_timeout(std::time::Duration::from_secs(5)),
            client.connect_peer_at_for_adoption(&peer_node, address, &owner),
        );
        let source = match connected {
            Ok(_) => panic!("the live pair must reject admission"),
            Err(DistError::Connection(DistTokioError::DynamicNameRejected {
                name,
                creation,
                source,
            })) => {
                assert_eq!(name, assigned);
                assert_eq!(creation, 72);
                source
            }
            Err(other) => panic!("expected a dynamic-name collision, got {other:?}"),
        };
        assert!(
            source
                .downcast_ref::<dreamvm_term::NodeIdentityCollision>()
                .is_some()
        );
        assert!(
            matches!(
                accepted,
                Err(DistTokioError::ClosedDuringHandshake {
                    reason: erly_erldist::CloseReason::Eof,
                })
            ),
            "the acceptor must see EOF before a challenge reply; got {accepted:?}"
        );
        assert!(NodeIdentityReservation::exact(assigned.clone(), 72).is_err());

        drop(blocker);
        assert!(NodeIdentityReservation::exact(assigned, 72).is_ok());
    }

    #[tokio::test]
    async fn dynamic_auth_failure_rolls_back_the_admitted_local_pair() {
        use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

        let assigned = NodeName::parse("auth-rollback-assigned@127.0.0.1").unwrap();
        let peer_node = NodeName::parse("auth-rollback-assigner@127.0.0.1").unwrap();
        let peer_identity = HandshakeIdentity::new(
            peer_node.clone(),
            81,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &peer_identity,
            "server-cookie",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions {
                dynamic_name_assigner: Some(Arc::new({
                    let assigned = assigned.clone();
                    move |_| Some((assigned.clone(), 82))
                })),
                ..AcceptOptions::default()
            },
        )
        .await
        .unwrap();
        let address = listener.local_addr();
        let client = DistClient::dynamic(
            "127.0.0.1",
            "wrong-client-cookie",
            Arc::new(AtomTable::default()),
        )
        .unwrap();
        let (_domain, owner) = dynamic_identity_owner();

        let (accepted, connected) = tokio::join!(
            listener.accept_with_timeout(std::time::Duration::from_secs(5)),
            client.connect_peer_at_for_adoption(&peer_node, address, &owner),
        );
        assert!(accepted.is_err());
        assert!(connected.is_err());
        assert!(
            NodeIdentityReservation::exact(assigned, 82).is_ok(),
            "a failed authentication must drop its provisional admission"
        );
    }

    #[test]
    fn dropping_a_dynamic_attempt_rolls_back_callback_admission() {
        let assigned = NodeName::parse("cancel-rollback-assigned@127.0.0.1").unwrap();
        let client = DistClient::dynamic(
            "127.0.0.1",
            "cancel-rollback",
            Arc::new(AtomTable::default()),
        )
        .unwrap();
        let (admission, pending) = client.dynamic_name_admission();
        let admission = admission.expect("dynamic clients install admission");
        admission(&assigned, 92).expect("the exact pair starts free");
        assert!(NodeIdentityReservation::exact(assigned.clone(), 92).is_err());

        drop(admission);
        drop(pending);
        assert!(
            NodeIdentityReservation::exact(assigned, 92).is_ok(),
            "dropping a cancelled attempt must release its pending reservation"
        );
    }

    #[tokio::test]
    async fn cancelling_a_timed_out_dynamic_connect_after_admission_rolls_back() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        fn frame2(body: &[u8]) -> Vec<u8> {
            let mut frame = Vec::with_capacity(body.len() + 2);
            frame.extend_from_slice(&(body.len() as u16).to_be_bytes());
            frame.extend_from_slice(body);
            frame
        }

        let assigned = NodeName::parse("timeout-assigned@127.0.0.1").unwrap();
        let peer_node = NodeName::parse("timeout-assigner@127.0.0.1").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (reply_seen_tx, reply_seen_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn({
            let assigned = assigned.clone();
            let peer_node = peer_node.clone();
            async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut length = [0; 2];
                stream.read_exact(&mut length).await.unwrap();
                let mut name = vec![0; u16::from_be_bytes(length) as usize];
                stream.read_exact(&mut name).await.unwrap();

                let mut named = Vec::new();
                named.push(b's');
                named.extend_from_slice(b"named:");
                named.extend_from_slice(&(assigned.as_str().len() as u16).to_be_bytes());
                named.extend_from_slice(assigned.as_str().as_bytes());
                named.extend_from_slice(&122u32.to_be_bytes());
                stream.write_all(&frame2(&named)).await.unwrap();

                let mut challenge = Vec::new();
                challenge.push(b'N');
                challenge.extend_from_slice(&DFlags::default().bits().to_be_bytes());
                challenge.extend_from_slice(&12345u32.to_be_bytes());
                challenge.extend_from_slice(&121u32.to_be_bytes());
                challenge.extend_from_slice(&(peer_node.as_str().len() as u16).to_be_bytes());
                challenge.extend_from_slice(peer_node.as_str().as_bytes());
                stream.write_all(&frame2(&challenge)).await.unwrap();

                stream.read_exact(&mut length).await.unwrap();
                let mut reply = vec![0; u16::from_be_bytes(length) as usize];
                stream.read_exact(&mut reply).await.unwrap();
                assert_eq!(reply.first(), Some(&b'r'));
                let _ = reply_seen_tx.send(());
                let _ = release_rx.await;
            }
        });
        let client = DistClient::dynamic(
            "127.0.0.1",
            "timeout-cancellation",
            Arc::new(AtomTable::default()),
        )
        .unwrap();
        let (_domain, owner) = dynamic_identity_owner();
        let mut connect =
            Box::pin(client.connect_peer_at_for_adoption(&peer_node, address, &owner));

        tokio::select! {
            result = &mut connect => {
                match result {
                    Ok(_) => panic!("the scripted peer must not complete authentication"),
                    Err(error) => panic!("the connection ended before cancellation: {error}"),
                }
            }
            result = reply_seen_rx => result.unwrap(),
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut connect)
                .await
                .is_err(),
            "the scripted peer deliberately withholds the challenge acknowledgement"
        );
        drop(connect);
        assert!(
            NodeIdentityReservation::exact(assigned, 122).is_ok(),
            "dropping the timed-out connect future must release its admitted pair"
        );

        let _ = release_tx.send(());
        server.await.unwrap();
    }

    // The scheduler-inbox route owns the complete modern unlink response. It
    // retires connection relationship state, publishes one process event, and
    // emits one wire acknowledgement without a later process-side duplicate.
    #[tokio::test]
    async fn scheduler_inbox_unlink_retires_pair_and_emits_one_ack() {
        use std::time::Duration;

        let (mut peer, mut server_connection) = connected_test_peer().await;
        let atom_table = Arc::new(AtomTable::default());
        let domain = distributed_identity("unlink-target-client@127.0.0.1", 1);
        let local = domain.mint_pid(11, 0).unwrap();
        let remote = ErlPid::new(Atom::known("server@127.0.0.1"), 22, 0, 2);
        peer.dist_links.insert(local.clone(), remote.clone());
        let (inbox, receiver) = DistInbox::new_in_domain(domain);

        let outcome = peer
            .route_events_to_inbox(
                vec![DistEvent::Message(Box::new(DistMessage::UnlinkId {
                    id: 37,
                    from: remote.clone(),
                    to: local.to_erly(),
                }))],
                &inbox,
                &atom_table,
            )
            .await
            .expect("route one scheduler-inbox unlink");

        assert_eq!(outcome.routed, 1);
        assert!(!peer.dist_links.contains(&local, &remote));
        assert!(matches!(
            receiver.drain().as_slice(),
            [DreamDistEvent::Unlink { to, from, id }]
                if to == &local && from.to_erly() == remote && *id == 37
        ));

        let mut messages = Vec::new();
        for _ in 0..8 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll unlink acknowledgement")
            {
                if let DistEvent::Message(message) = event {
                    messages.push(*message);
                }
            }
            if !messages.is_empty() {
                break;
            }
        }
        assert!(matches!(
            messages.as_slice(),
            [DistMessage::UnlinkIdAck { id, from, to }]
                if *id == 37 && from == &local.to_erly() && to == &remote
        ));

        let duplicate = server_connection
            .poll_with_timeout(Duration::from_millis(250))
            .await
            .expect("poll for a duplicate unlink acknowledgement")
            .into_iter()
            .any(|event| matches!(event, DistEvent::Message(_)));
        assert!(
            !duplicate,
            "one inbound unlink emits exactly one acknowledgement"
        );
    }

    // A peer that sends UNLINK_ID and immediately closes produces a poll batch
    // carrying both the message and a `Closed` event. Routing the message tries
    // to write the optimistic UNLINK_ID_ACK to the now-dead socket; that write
    // fails. The failed *optimistic* ack must not abort the routing cycle -- it
    // must fold into a clean ConnectionClosed so the batch's node-down is still
    // reported (and, at the caller, routing for other peers is not skipped).
    #[tokio::test]
    async fn optimistic_unlink_ack_send_failure_folds_into_clean_nodedown() {
        let (mut peer, server_connection) = connected_test_peer().await;
        let (inbox, _rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
        let atom_table = Arc::new(AtomTable::default());
        let local_node: Atom = "client@127.0.0.1".parse().unwrap();
        let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
        let local = ErlPid::new(local_node, 11, 0, 0);
        let remote = ErlPid::new(remote_node, 22, 0, 0);

        // Close the server end, then drive the peer's socket until a write
        // genuinely fails (loopback RST after close), so the ack in
        // `route_events_to_inbox` is guaranteed to hit a dead transport. Bounded
        // so a still-healthy socket fails the test loudly instead of hanging.
        drop(server_connection);
        let mut broke = false;
        for _ in 0..2000 {
            if peer
                .conn
                .send(DistMessage::UnlinkIdAck {
                    id: 1,
                    from: local.clone(),
                    to: remote.clone(),
                })
                .await
                .is_err()
            {
                broke = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(
            broke,
            "closing the server must eventually break the peer's socket writes"
        );

        // The batch a closing peer produces: an UNLINK_ID (needs an ack) followed
        // by the connection-close event. Before the fix, the ack's send error
        // propagated via `?` and this call returned `Err`, dropping the clean
        // node-down and aborting the caller's whole multi-peer routing cycle.
        let outcome = peer
            .route_events_to_inbox(
                vec![
                    DistEvent::Message(Box::new(DistMessage::UnlinkId {
                        id: 7,
                        from: remote.clone(),
                        to: local.clone(),
                    })),
                    DistEvent::Closed {
                        reason: erly_erldist::NodeDownReason::ConnectionClosed,
                    },
                ],
                &inbox,
                &atom_table,
            )
            .await
            .expect("a failed optimistic ack must not abort routing");

        assert_eq!(
            outcome.closed,
            Some(NodeDownCause::ConnectionClosed),
            "the closing peer's node-down must survive the failed optimistic ack"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn direct_route_binds_a_confirmed_spawn_reply_link() {
        use dreamvm_process::{DistSpawnReplyState, SpawnOpts};
        use dreamvm_term::OffHeapTerm;
        use erly_erldist::{SpawnReplyFlags, SpawnResult};

        let (mut peer, _server_connection) = connected_test_peer().await;
        let atom_table = Arc::new(AtomTable::default());
        let server_node: Atom = "server@127.0.0.1".parse().unwrap();
        let domain = distributed_identity("direct-link-client@127.0.0.1", 1);
        let mut table = ProcessTable::new_in_domain(Arc::clone(&atom_table), domain.clone());
        let requester = table.spawn(SpawnOpts::default());
        let request_ref = domain.mint_ref([81, 0, 0]).unwrap();
        table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("server@127.0.0.1").unwrap(),
                reply_tag: OffHeapTerm::detach(&Term::atom("spawn_reply".parse().unwrap())),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: false,
                monitor_tag: None,
            },
        );
        let requester_wire = requester.to_erly();
        let child = ErlPid::new(server_node, 82, 0, 2);
        let child_identity = DreamPid::external(child.clone());
        let request_ref_wire = request_ref.to_erly();

        let outcome = peer
            .route_events(
                vec![DistEvent::Message(Box::new(DistMessage::SpawnReply {
                    request_id: request_ref_wire,
                    to: requester_wire,
                    flags: SpawnReplyFlags::from_raw(1),
                    result: SpawnResult::Spawned(child.clone()),
                    trace_token: None,
                }))],
                &mut table,
                &atom_table,
            )
            .await
            .unwrap();

        assert_eq!(outcome.routed, 1);
        assert!(peer.dist_links.contains(&requester, &child));
        assert!(
            table
                .get(&requester)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| rare.links.contains(&child_identity))
        );
        assert!(table.pending_dist_spawn_links.is_empty());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn direct_route_flushes_late_spawn_reply_cleanup() {
        use std::time::Duration;

        use dreamvm_process::DistSpawnCleanupState;
        use erly_erldist::{SpawnReplyFlags, SpawnResult};

        let (mut peer, mut server_connection) = connected_test_peer().await;
        let atom_table = Arc::new(AtomTable::default());
        let server_node: Atom = "server@127.0.0.1".parse().unwrap();
        let domain = distributed_identity("direct-cleanup-client@127.0.0.1", 1);
        let mut table = ProcessTable::new_in_domain(Arc::clone(&atom_table), domain.clone());
        let requester = domain.mint_pid(83, 0).unwrap();
        let request_ref = domain.mint_ref([84, 0, 0]).unwrap();
        table.record_dist_spawn_cleanup(
            requester.clone(),
            request_ref.clone(),
            DistSpawnCleanupState {
                peer_node: erly_symbols::NodeName::parse("server@127.0.0.1").unwrap(),
                link: true,
                monitor: true,
                abandoned: true,
                exit_reason: None,
            },
        );
        let requester_wire = requester.to_erly();
        let request_ref_wire = request_ref.to_erly();
        let child = ErlPid::new(server_node, 85, 0, 2);

        peer.route_events(
            vec![DistEvent::Message(Box::new(DistMessage::SpawnReply {
                request_id: request_ref_wire,
                to: requester_wire,
                flags: SpawnReplyFlags::from_raw(3),
                result: SpawnResult::Spawned(child.clone()),
                trace_token: None,
            }))],
            &mut table,
            &atom_table,
        )
        .await
        .unwrap();

        assert!(!table.has_dist_spawn_cleanup(&requester, &request_ref));
        assert!(table.pending_dist_demonitors.is_empty());
        assert!(table.pending_dist_spawn_links.is_empty());

        let mut messages = Vec::new();
        for _ in 0..8 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll direct spawn-reply cleanup")
            {
                if let DistEvent::Message(message) = event {
                    messages.push(*message);
                }
            }
            if messages.len() == 2 {
                break;
            }
        }
        assert_eq!(messages.len(), 2);
        assert!(matches!(
            &messages[0],
            DistMessage::DemonitorP {
                from,
                to: MonitorTarget::Pid(target),
                ref_,
            } if from.id() == requester.id()
                && target == &child
                && ref_.ids().first() == request_ref.ids().first()
        ));
        // The test peer negotiated `DFLAG_EXIT_PAYLOAD` (in `DFlags::default()`),
        // so the spawn-link reject exit is the `DOP_PAYLOAD_EXIT` variant.
        assert!(matches!(
            &messages[1],
            DistMessage::PayloadExit { from, to, reason, .. }
                if from.id() == requester.id()
                    && to == &child
                    && matches!(reason, EtfTerm::Atom(atom) if atom.as_str() == "abandoned")
        ));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn direct_driver_closes_peer_when_spawn_cleanup_budget_is_full() {
        use dreamvm_process::{DistSpawnCleanupState, DistributedSpawnCleanupLimit};

        let (mut peer, _server_connection) = connected_test_peer().await;
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atom_table));
        table.set_dist_spawn_cleanup_limit(
            DistributedSpawnCleanupLimit::new(1).expect("non-zero test limit"),
        );
        let requester = table
            .identity_domain()
            .mint_pid(90, 0)
            .expect("valid requester");
        let first_ref = table
            .identity_domain()
            .mint_ref([91, 0, 0])
            .expect("valid first ref");
        let overflow_ref = table
            .identity_domain()
            .mint_ref([92, 0, 0])
            .expect("valid overflow ref");
        let peer_node = peer.peer_name();
        let cleanup = || DistSpawnCleanupState {
            peer_node: peer_node.clone(),
            link: true,
            monitor: true,
            abandoned: true,
            exit_reason: None,
        };

        assert!(table.record_dist_spawn_cleanup(requester.clone(), first_ref, cleanup()));
        assert!(!table.record_dist_spawn_cleanup(requester, overflow_ref, cleanup()));
        assert_eq!(table.dist_spawn_cleanup_len(), 1);

        let outcome = peer
            .route_events(Vec::new(), &mut table, &atom_table)
            .await
            .expect("quarantine is a typed connection close");
        assert!(matches!(
            outcome.closed,
            Some(NodeDownCause::ConnectionClosed)
        ));
        assert_eq!(
            table.dist_spawn_cleanup_len(),
            0,
            "direct node-down apply retires every cleanup owned by the peer"
        );
    }

    #[tokio::test]
    async fn queued_remote_relationships_receive_noproc_before_established_exit_fanout() {
        use std::time::Duration;

        let (mut peer, mut server_connection) = connected_test_peer().await;
        let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
        let domain = distributed_identity("queued-client@127.0.0.1", 1);
        let local = domain.mint_pid(40, 0).unwrap();
        let queued_linker = ErlPid::new(remote_node.clone(), 51, 0, 2);
        let queued_linker_identity = DreamPid::external(queued_linker.clone());
        let established_linker = ErlPid::new(remote_node.clone(), 52, 0, 2);
        let queued_watcher = ErlPid::new(remote_node.clone(), 53, 0, 2);
        let established_watcher = ErlPid::new(remote_node.clone(), 54, 0, 2);
        let queued_ref = ErlRef::new(remote_node.clone(), 2, &[61]).unwrap();
        let queued_ref_identity = DreamRef::external(queued_ref.clone());
        let established_ref = ErlRef::new(remote_node, 2, &[62]).unwrap();
        let watched_name: Atom = "queued_name".parse().unwrap();
        peer.dist_links.insert(local.clone(), queued_linker.clone());
        peer.dist_links
            .insert(local.clone(), established_linker.clone());
        peer.dist_monitors.insert_named(
            queued_ref.clone(),
            watched_name.clone(),
            queued_watcher.clone(),
        );
        assert!(peer.dist_monitors.bind_named(&queued_ref, local.clone()));
        peer.dist_monitors.insert(
            established_ref.clone(),
            local.clone(),
            established_watcher.clone(),
        );

        assert!(
            peer.send_queued_link_noproc(&local, &queued_linker_identity)
                .await
                .unwrap()
        );
        assert!(
            peer.send_queued_monitor_noproc(&queued_ref_identity)
                .await
                .unwrap()
        );
        peer.notify_local_exit(&local, &EtfTerm::Atom("boom".parse().unwrap()), None)
            .await
            .unwrap();

        let mut messages = Vec::new();
        for _ in 0..8 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll relationship exits")
            {
                if let DistEvent::Message(message) = event {
                    messages.push(*message);
                }
            }
            if messages.len() == 4 {
                break;
            }
        }
        assert_eq!(messages.len(), 4, "one terminal control per relationship");

        // The test peer negotiates `DFlags::default()`, which includes
        // `DFLAG_EXIT_PAYLOAD`, so every reverse exit / monitor-down crosses
        // the wire as the payload variant (`DOP_PAYLOAD_EXIT` /
        // `DOP_PAYLOAD_MONITOR_P_EXIT`), not the legacy inline-reason op.
        let is_atom = |term: &EtfTerm, expected: &str| matches!(term, EtfTerm::Atom(atom) if atom.as_str() == expected);
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadExit { to, reason, .. }
                if to == &queued_linker && is_atom(reason, "noproc")
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadExit { to, reason, .. }
                if to == &established_linker && is_atom(reason, "boom")
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadMonitorPExit {
                from: MonitorTarget::Name(name),
                to,
                ref_,
                reason,
            } if name == &watched_name
                && to == &queued_watcher
                && ref_ == &queued_ref
                && is_atom(reason, "noproc")
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadMonitorPExit {
                from: MonitorTarget::Pid(target),
                to,
                ref_,
                reason,
            } if target.id() == local.to_erly().id()
                && to == &established_watcher
                && ref_ == &established_ref
                && is_atom(reason, "boom")
        )));
        assert!(peer.dist_links.is_empty());
        assert!(peer.dist_monitors.is_empty());
    }

    #[tokio::test]
    async fn full_plaintext_output_rejects_noproc_and_teardown_controls_atomically() {
        let (mut peer, stalled_server) = connected_test_peer().await;
        let _stalled_server = stalled_server;
        let local = DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 71, 0, 1));
        let remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 72, 0, 2);
        let remote_identity = DreamPid::external(remote.clone());
        let teardown_local =
            DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 74, 0, 1));
        let teardown_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 75, 0, 2);
        let teardown_target = DistMonitorTarget::Pid(DreamPid::external(teardown_remote.clone()));
        let teardown_ref =
            DreamRef::external(ErlRef::new("client@127.0.0.1".parse().unwrap(), 1, &[76]).unwrap());

        peer.send_monitor_p(&teardown_local, &teardown_target, teardown_ref.clone())
            .await
            .expect("the initial monitor enters the live relationship table");
        peer.send_link(
            &teardown_local,
            &DreamPid::external(teardown_remote.clone()),
        )
        .await
        .expect("the initial link enters the live relationship table");

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        peer.send_exit2(
            &local,
            &remote_identity,
            &Term::binary(vec![0xA7; 24 * 1024 * 1024]),
        )
        .await
        .expect("the first control frame may overshoot the bounded queue");
        #[cfg(feature = "term-heap-kernel-migration")]
        peer.send_exit2_preencoded(
            &local,
            &remote_identity,
            EtfTerm::Binary(vec![0xA7; 24 * 1024 * 1024]),
            None,
        )
        .await
        .expect("the first control frame may overshoot the bounded queue");
        assert!(
            peer.pending_write_bytes() >= 16 * 1024 * 1024,
            "the non-reading peer must retain a queue at the transport cap"
        );

        let reverse_exit_error = peer
            .notify_local_exit(
                &teardown_local,
                &EtfTerm::Atom(Atom::known("reverse_exit")),
                None,
            )
            .await
            .expect_err("the saturated queue rejects reverse link-exit fanout");
        assert!(matches!(
            reverse_exit_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            peer.dist_links.contains(&teardown_local, &teardown_remote),
            "a rejected reverse exit leaves the exact link for connection teardown"
        );

        peer.dist_links.insert(local.clone(), remote.clone());
        let link_error = peer
            .send_queued_link_noproc(&local, &remote_identity)
            .await
            .expect_err("the saturated queue rejects the noproc frame");
        assert!(matches!(
            link_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            !peer.dist_links.contains(&local, &remote),
            "the exact queued link is retired before the uncertain write"
        );

        let monitor_ref =
            DreamRef::external(ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[73]).unwrap());
        peer.dist_monitors
            .insert(monitor_ref.to_erly(), local, remote);
        let monitor_error = peer
            .send_queued_monitor_noproc(&monitor_ref)
            .await
            .expect_err("the saturated queue rejects the monitor noproc frame");
        assert!(matches!(
            monitor_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            peer.dist_monitors.is_empty(),
            "the exact queued monitor is retired before the uncertain write"
        );

        let demonitor_error = peer
            .send_demonitor_p_target(&teardown_local, &teardown_target, &teardown_ref)
            .await
            .expect_err("the saturated queue rejects the demonitor frame");
        assert!(matches!(
            demonitor_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            peer.local_monitors.contains(&teardown_ref),
            "a rejected demonitor leaves the relationship for connection teardown"
        );

        let unlink_error = peer
            .send_unlink(
                77,
                &teardown_local,
                &DreamPid::external(teardown_remote.clone()),
            )
            .await
            .expect_err("the saturated queue rejects the unlink frame");
        assert!(matches!(
            unlink_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            peer.dist_links.contains(&teardown_local, &teardown_remote),
            "a rejected unlink leaves the relationship for connection teardown"
        );

        let setup_local =
            DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 78, 0, 1));
        let setup_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 79, 0, 2);
        let setup_target = DistMonitorTarget::Pid(DreamPid::external(setup_remote.clone()));
        let setup_ref =
            DreamRef::external(ErlRef::new("client@127.0.0.1".parse().unwrap(), 1, &[80]).unwrap());
        let monitor_error = peer
            .send_monitor_p(&setup_local, &setup_target, setup_ref.clone())
            .await
            .expect_err("the saturated queue rejects new monitor setup");
        assert!(matches!(
            monitor_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            !peer.local_monitors.contains(&setup_ref),
            "a rejected monitor setup never becomes connection state"
        );

        let link_error = peer
            .send_link(&setup_local, &DreamPid::external(setup_remote.clone()))
            .await
            .expect_err("the saturated queue rejects new link setup");
        assert!(matches!(
            link_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            !peer.dist_links.contains(&setup_local, &setup_remote),
            "a rejected link setup never becomes connection state"
        );

        let cleanup_requester =
            DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 81, 0, 1));
        let cleanup_child =
            DreamPid::external(ErlPid::new("server@127.0.0.1".parse().unwrap(), 82, 0, 2));
        peer.bind_spawn_reply_link(&cleanup_requester, &cleanup_child);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let cleanup_error = peer
            .send_spawn_link_exit(
                &cleanup_requester,
                &cleanup_child,
                &Term::atom(Atom::known("abandoned")),
            )
            .await
            .expect_err("the saturated queue rejects spawn-link cleanup");
        #[cfg(feature = "term-heap-kernel-migration")]
        let cleanup_error = peer
            .send_spawn_link_exit_owned(
                &cleanup_requester,
                &cleanup_child,
                OwnedTerm::portable_atom(Atom::known("abandoned")),
            )
            .await
            .expect_err("the saturated queue rejects spawn-link cleanup");
        assert!(matches!(
            cleanup_error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert!(
            !peer
                .dist_links
                .contains(&cleanup_requester, &cleanup_child.to_erly()),
            "rejected spawn-link cleanup retires the exact confirmed link"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn spawn_reply_links_bind_before_exit_and_abandon_with_exact_reason() {
        use std::time::Duration;

        let (mut peer, mut server_connection) = connected_test_peer().await;
        let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
        let domain = distributed_identity("spawn-reply-client@127.0.0.1", 1);
        let requester = domain.mint_pid(70, 0).unwrap();
        let linked_child = DreamPid::external(ErlPid::new(remote_node.clone(), 71, 0, 2));
        let abandoned_child = DreamPid::external(ErlPid::new(remote_node, 72, 0, 2));
        peer.bind_spawn_reply_link(&requester, &linked_child);
        peer.notify_local_exit(
            &requester,
            &EtfTerm::Atom("shutdown".parse().unwrap()),
            None,
        )
        .await
        .unwrap();
        let abandoned = Term::atom("abandoned".parse().unwrap());
        peer.send_spawn_link_exit(&requester, &abandoned_child, &abandoned)
            .await
            .unwrap();

        let mut messages = Vec::new();
        for _ in 0..8 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll spawn-link exits")
            {
                if let DistEvent::Message(message) = event {
                    messages.push(*message);
                }
            }
            if messages.len() == 2 {
                break;
            }
        }
        // The test peer negotiated `DFLAG_EXIT_PAYLOAD` (in `DFlags::default()`),
        // so both spawn-link reject exits are the `DOP_PAYLOAD_EXIT` variant.
        let is_atom = |term: &EtfTerm, expected: &str| matches!(term, EtfTerm::Atom(atom) if atom.as_str() == expected);
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadExit { to, reason, .. }
                if to == &linked_child.to_erly() && is_atom(reason, "shutdown")
        )));
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadExit { to, reason, .. }
                if to == &abandoned_child.to_erly() && is_atom(reason, "abandoned")
        )));
        assert!(peer.dist_links.is_empty());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn stale_same_node_link_target_receives_exact_wire_noproc() {
        use std::time::Duration;

        let (mut peer, mut server_connection) = connected_test_peer().await;
        let atoms = Arc::new(AtomTable::default());
        let domain = distributed_identity("client@127.0.0.1", 3);
        let mut table = ProcessTable::new_in_domain(Arc::clone(&atoms), domain.clone());
        let resident = table.spawn(Default::default());
        let stale = ErlPid::new(
            domain.wire_identity().atom().clone(),
            resident.id(),
            resident.serial(),
            0,
        );
        let remote = ErlPid::new(Atom::known("server@127.0.0.1"), 71, 0, 2);
        let (inbox, receiver) = DistInbox::new_in_domain(domain);

        peer.route_events_to_inbox(
            vec![DistEvent::Message(Box::new(DistMessage::Link {
                from: remote.clone(),
                to: stale.clone(),
            }))],
            &inbox,
            &atoms,
        )
        .await
        .expect("stale same-node LINK is a valid noproc operation");
        apply_events_to_table(receiver.drain(), &mut table, &atoms);
        let pending = table.take_pending_dist_relationship_noprocs();
        let [
            dreamvm_process::PendingDistRelationshipNoproc::Link {
                local,
                remote: retained_remote,
            },
        ] = pending.as_slice()
        else {
            panic!("stale LINK must queue one connection-routed noproc");
        };
        assert!(
            peer.send_queued_link_noproc(local, retained_remote)
                .await
                .expect("send stale LINK noproc"),
            "the optimistic connection record must survive through noproc send"
        );

        let mut messages = Vec::new();
        for _ in 0..4 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll stale-link reply")
            {
                if let DistEvent::Message(message) = event {
                    messages.push(*message);
                }
            }
            if !messages.is_empty() {
                break;
            }
        }
        assert!(messages.iter().any(|message| matches!(
            message,
            DistMessage::PayloadExit { from, to, reason, .. }
                if from == &stale
                    && to == &remote
                    && matches!(reason, EtfTerm::Atom(atom) if atom.as_str() == "noproc")
        )));
        assert!(
            table.get(&resident).is_some(),
            "stale target must not address the colliding resident process"
        );
    }

    #[test]
    fn dynamic_client_requests_a_hidden_peer_assigned_name() {
        let client = DistClient::dynamic("local.test", "cookie", Arc::new(AtomTable::default()))
            .expect("dynamic host identity parses");

        assert_eq!(client.local_node_name().as_str(), "undefined@local.test");
        assert_eq!(client.local_creation(), 0);
        assert!(client.requests_dynamic_name());
        assert!(!client.identity.dflags.contains(DFlag::Published));
    }

    #[tokio::test]
    async fn monitor_exit_requires_the_recorded_watcher_before_retiring_channel() {
        // The VM owns its current incarnation before distribution peers and
        // external identities can retain leases for that visible pair.
        let domain = distributed_identity("client@127.0.0.1", 1);
        let (mut peer, _server_connection) = connected_test_peer().await;
        let atom_table = Arc::new(AtomTable::default());
        let local_node: Atom = "client@127.0.0.1".parse().unwrap();
        let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
        let expected_watcher = ErlPid::new(local_node.clone(), 41, 0, 1);
        let wrong_watcher = ErlPid::new(local_node.clone(), 42, 0, 1);
        let remote_target = ErlPid::new(remote_node, 7, 0, 2);
        let ref_ = ErlRef::new(local_node, 1, &[99]).unwrap();
        let reason = EtfTerm::Atom("normal".parse().unwrap());
        let canonical_ref = domain.classify_ref(ref_.clone(), None).unwrap();
        let canonical_watcher = domain.classify_pid(expected_watcher.clone(), None).unwrap();
        assert!(canonical_ref.local_parts(&domain).is_some());
        assert!(canonical_watcher.local_parts(&domain).is_some());
        let canonical_target = DreamPid::external(remote_target.clone());
        peer.record_local_channel_monitor(
            canonical_ref.clone(),
            canonical_watcher,
            canonical_target,
        );

        let (tx, rx) = DistInbox::new_in_domain(domain);
        peer.route_events_to_inbox(
            vec![DistEvent::Message(Box::new(DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(remote_target.clone()),
                to: wrong_watcher.clone(),
                ref_: ref_.clone(),
                reason: reason.clone(),
            }))],
            &tx,
            &atom_table,
        )
        .await
        .unwrap();
        assert!(
            peer.local_monitors.contains(&canonical_ref),
            "a ref hit for another watcher must not consume the channel monitor"
        );
        assert!(matches!(
            rx.drain().as_slice(),
            [DreamDistEvent::MonitorPExit {
                recipient: DistMonitorRecipient::Process(pid),
                ..
            }] if pid.to_erly().id() == wrong_watcher.id()
        ));

        peer.route_events_to_inbox(
            vec![DistEvent::Message(Box::new(DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(remote_target),
                to: expected_watcher,
                ref_: ref_.clone(),
                reason,
            }))],
            &tx,
            &atom_table,
        )
        .await
        .unwrap();
        assert!(matches!(
            rx.drain().as_slice(),
            [DreamDistEvent::MonitorPExit {
                recipient: DistMonitorRecipient::ChannelAlias,
                ref_: event_ref,
                ..
            }] if event_ref.local_parts(tx.identity_domain()).is_some()
                && event_ref.ids() == [99, 0, 0]
        ));
        assert!(
            !peer.local_monitors.contains(&canonical_ref),
            "the matching later completion retires the channel monitor exactly once"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn monitor_request_and_rollback_share_the_live_wire_ref() {
        use std::time::Duration;

        let (mut peer, mut server_connection) = connected_test_peer().await;
        let domain = distributed_identity("monitor-client@127.0.0.1", 1);
        let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
        let canonical_ref = domain.mint_ref([71, 72, 73]).unwrap();
        let watcher = domain.mint_pid(5, 0).unwrap();
        let wire_target = ErlPid::new(remote_node, 9, 0, 2);
        let target = OffVmRemoteChannelTarget::Pid(DreamPid::external(wire_target.clone()));

        peer.send_channel_monitor_p(&watcher, &target, canonical_ref.clone())
            .await
            .expect("send monitor");
        peer.send_term(
            &wire_target,
            &OffHeapTerm::detach(&Term::reference(canonical_ref.clone())),
            None,
            false,
            None,
        )
        .await
        .expect("send request alias");

        let mut monitor_ref = None;
        let mut request_ref = None;
        for _ in 0..4 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll server")
            {
                let DistEvent::Message(message) = event else {
                    continue;
                };
                match message.as_ref() {
                    DistMessage::MonitorP { ref_, .. } => monitor_ref = Some(ref_.clone()),
                    DistMessage::Send {
                        message: EtfTerm::Reference(ref_),
                        ..
                    }
                    | DistMessage::SendSender {
                        message: EtfTerm::Reference(ref_),
                        ..
                    } => request_ref = Some(ref_.clone()),
                    _ => {}
                }
            }
            if monitor_ref.is_some() && request_ref.is_some() {
                break;
            }
        }
        let monitor_ref = monitor_ref.expect("monitor control reached peer");
        let request_ref = request_ref.expect("request alias reached peer");
        assert_eq!(monitor_ref, request_ref);
        assert_eq!(monitor_ref.creation(), 1);
        assert_eq!(monitor_ref, canonical_ref.to_erly());
        assert!(
            peer.local_monitors.contains(&canonical_ref),
            "the local table remains keyed by the provenance-bearing ref"
        );

        assert!(
            peer.rollback_channel_monitor_p(&canonical_ref)
                .await
                .expect("rollback")
        );
        assert!(!peer.local_monitors.contains(&canonical_ref));
        let mut demonitor_ref = None;
        for _ in 0..4 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll rollback")
            {
                if let DistEvent::Message(message) = event
                    && let DistMessage::DemonitorP { ref_, .. } = *message
                {
                    demonitor_ref = Some(ref_);
                }
            }
            if demonitor_ref.is_some() {
                break;
            }
        }
        assert_eq!(demonitor_ref, Some(monitor_ref));
    }

    /// The advertised handshake flags must include every bit OTP 26+ marks
    /// mandatory.  `DFLAG_DIST_MANDATORY = DFLAG_DIST_MANDATORY_25 |
    /// DFLAG_DIST_MANDATORY_26`; the OTP-26 additions are `DFLAG_V4_NC` and
    /// `DFLAG_UNLINK_ID`.  An OTP 26+ node rejects an initiator missing any
    /// mandatory bit.
    #[test]
    fn default_dflags_includes_otp26_mandatory_flags() {
        let flags = default_dflags(false);
        assert!(
            flags.contains(DFlag::V4Nc),
            "DFLAG_V4_NC is mandatory in OTP 26+; the pinned OTP 29.0.5 node \
             rejects an initiator that omits it"
        );
        assert!(
            flags.contains(DFlag::UnlinkId),
            "DFLAG_UNLINK_ID is mandatory in OTP 26+"
        );
        assert!(
            flags.contains(DFlag::BigCreation),
            "DFLAG_BIG_CREATION is mandatory (OTP 25 set)"
        );
    }

    /// DREAM's OTP-29 I/O servers implement the modern encoded request
    /// protocol. Peers must not downgrade remote-shell requests to the legacy
    /// tuple shape by treating DREAM as a pre-R16 node.
    #[test]
    fn default_dflags_includes_unicode_io() {
        for published in [false, true] {
            assert!(
                default_dflags(published).contains(DFlag::UnicodeIo),
                "DFLAG_UNICODE_IO must be advertised in hidden and published modes"
            );
        }
    }

    /// The hidden default never advertises `DFLAG_PUBLISHED`; passing
    /// `published = true` adds exactly that
    /// bit and leaves the mandatory set intact.
    #[test]
    fn default_dflags_published_toggle() {
        let hidden = default_dflags(false);
        assert!(
            !hidden.contains(DFlag::Published),
            "hidden default must not advertise DFLAG_PUBLISHED"
        );
        let visible = default_dflags(true);
        assert!(
            visible.contains(DFlag::Published),
            "published = true must advertise DFLAG_PUBLISHED for visible-node mode"
        );
        assert!(
            visible.contains(DFlag::V4Nc) && visible.contains(DFlag::UnlinkId),
            "toggling Published must not drop the mandatory OTP-26 flags"
        );
    }

    /// `DFLAG_FRAGMENTS` (0x800000) must be in the advertised handshake flags so
    /// that DREAM negotiates send-side fragmentation with every peer.  Without it:
    ///
    /// 1. OTP will not send fragmented messages to DREAM (a peer that has not
    ///    advertised the flag must not receive `DIST_FRAG_HEADER`/`DIST_FRAG_CONT`
    ///    frames per `erl_dist_protocol.md`).
    /// 2. erly's `Connection::send()` will not fragment DREAM's own outbound
    ///    payloads, silently dropping large Phoenix Presence state replication
    ///    messages that exceed `ERTS_DIST_FRAGMENT_SIZE` (64 KiB).
    ///
    /// OTP reference: `erts/emulator/beam/dist.h:DFLAG_FRAGMENTS = 0x800000`.
    #[test]
    fn default_dflags_includes_fragments() {
        let flags = default_dflags(false);
        assert!(
            flags.contains(DFlag::Fragments),
            "DFLAG_FRAGMENTS must be advertised; large messages (>64 KiB) are \
             silently dropped without it"
        );
        // published = true must also carry the flag (the flag is connection-level,
        // not visibility-level).
        let visible = default_dflags(true);
        assert!(
            visible.contains(DFlag::Fragments),
            "DFLAG_FRAGMENTS must be present regardless of the Published toggle"
        );
    }

    /// `DFLAG_ALTACT_SIG` (`0x20 << 32`, bit 37) must be in the advertised
    /// handshake flags so that OTP-28+ peers use `DOP_ALTACT_SIG_SEND` (op 37)
    /// for alias-targeted and priority signals.  Without it, an OTP 28+ peer
    /// falls back to the legacy `ALIAS_SEND` (op 33); with it, every
    /// `gen_server:call` reply and priority send arrives via op 37.
    #[test]
    fn default_dflags_includes_altact_sig() {
        let flags = default_dflags(false);
        assert!(
            flags.contains(DFlag::AltactSig),
            "DFLAG_ALTACT_SIG must be advertised; without it OTP 28+ peers fall \
             back to DOP_ALIAS_SEND (op 33) for gen_server:call replies, bypassing \
             the DOP_ALTACT_SIG_SEND routing path"
        );
        let visible = default_dflags(true);
        assert!(
            visible.contains(DFlag::AltactSig),
            "DFLAG_ALTACT_SIG must be present regardless of the Published toggle"
        );
    }

    /// `default_dflags` must advertise `DFLAG_DIST_MONITOR` (0x08) and
    /// `DFLAG_DIST_MONITOR_NAME` (0x20).
    ///
    /// Without them a real BEAM peer's `erts_dsig_send_monitor` and
    /// `erts_dsig_send_m_exit` take the
    /// `~ctx->dflags & (DFLAG_DIST_MONITOR | DFLAG_DIST_MONITOR_NAME)` early
    /// return: it skips `DOP_MONITOR_P` / `DOP_MONITOR_P_EXIT` entirely and
    /// "reduce[s] this monitor to only supervise the connection", so a
    /// cross-node `monitor/2` never receives its `DOWN` until nodedown. Both
    /// flags are in OTP's `DFLAG_DIST_HOPEFULLY` and thus the
    /// `DFLAG_DIST_DEFAULT` every stock node advertises. DREAM-to-DREAM masked
    /// this because DREAM's own monitor send does not gate on the flag.
    #[test]
    fn default_dflags_includes_dist_monitor() {
        for published in [false, true] {
            let flags = default_dflags(published);
            assert!(
                flags.contains(DFlag::DistMonitor),
                "DFLAG_DIST_MONITOR must be advertised (published={published}); without \
                 it an OTP peer never sends DOP_MONITOR_P / DOP_MONITOR_P_EXIT and a \
                 cross-node monitor DOWN is silently dropped"
            );
            assert!(
                flags.contains(DFlag::DistMonitorName),
                "DFLAG_DIST_MONITOR_NAME must be advertised (published={published}) for \
                 name-target cross-node monitors"
            );
        }
    }

    /// A small message (payload < `FRAGMENT_SIZE`) must encode as a single
    /// length-prefixed frame, not a fragment sequence.
    ///
    /// This verifies that erly's `Connection::send()` -- which the DREAM send
    /// path delegates to -- does not fragment when the payload fits in one frame.
    /// The threshold is `ERTS_DIST_FRAGMENT_SIZE` = 64 KiB
    /// (`erts/emulator/beam/dist.h`).
    #[test]
    fn small_message_encodes_as_single_frame() {
        use erly_erldist::{Connection, DFlags, DistMessage, FRAGMENT_SIZE};

        // Negotiate with DFLAG_FRAGMENTS + DFLAG_DIST_HDR_ATOM_CACHE so the
        // atom-cache path (which is what DREAM negotiates) is exercised.
        let flags = DFlags::default();
        assert!(
            flags.contains(DFlag::Fragments),
            "DFlags::default() must include DFLAG_FRAGMENTS for this test"
        );
        let mut conn = Connection::establish(flags, 1, 1);

        // Build a binary payload just under the fragment threshold (no trailing
        // ETF terms, so the encoded body is dominated by the binary literal).
        let small_payload = erly_etf::Term::Binary(vec![0u8; FRAGMENT_SIZE / 2]);
        let to_pid = erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"test@localhost").unwrap(),
            1,
            0,
            1,
        );

        let frames = conn
            .send(DistMessage::Send {
                to: to_pid,
                message: small_payload,
                trace_token: None,
            })
            .expect("encode must succeed");

        // A single frame: the output bytes start with a 4-byte length prefix
        // and the entire payload fits in it.  Two or more frames would indicate
        // unintended fragmentation.
        let total_len = frames.len();
        let declared_len = u32::from_be_bytes(frames[..4].try_into().unwrap()) as usize;
        assert_eq!(
            total_len,
            4 + declared_len,
            "small message must produce exactly one length-prefixed frame; \
             got {} bytes where declared body is {} bytes",
            total_len,
            declared_len
        );
    }

    /// A large message (payload > `FRAGMENT_SIZE`) must be split into a
    /// `DIST_FRAG_HEADER` frame followed by one or more `DIST_FRAG_CONT` frames.
    /// The peer's inbound reassembly must recover the original message.
    ///
    /// This exercises the full send-side -> receive-side fragmentation round-trip
    /// at the erly `Connection` layer, which is what DREAM's send path delegates
    /// to once `DFLAG_FRAGMENTS` is negotiated.
    ///
    /// OTP wire format reference:
    /// - `DIST_FRAG_HEADER` (`'E'`, 69): first fragment, carries atom-cache header
    /// - `DIST_FRAG_CONT` (`'F'`, 70): continuation fragments
    /// - `ERTS_DIST_FRAGMENT_SIZE` = 64 KiB
    #[test]
    fn large_message_fragments_and_reassembles() {
        use erly_erldist::{Connection, DFlags, DistEvent, DistMessage};

        let flags = DFlags::default();
        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);

        // 200 KiB binary -- well above the 64 KiB threshold; must produce
        // at least 4 fragments (ceil(200 KiB / 64 KiB) = 4, accounting for
        // the atom-cache header overhead in the first fragment).
        let large_payload = erly_etf::Term::Binary(vec![0xAAu8; 200 * 1024]);
        let to_pid = erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"test@localhost").unwrap(),
            42,
            0,
            1,
        );

        let wire_bytes = sender
            .send(DistMessage::Send {
                to: to_pid.clone(),
                message: large_payload.clone(),
                trace_token: None,
            })
            .expect("large encode must succeed");

        // Verify more than one length-prefixed frame was produced.
        let mut remaining = wire_bytes.as_slice();
        let mut frame_count = 0usize;
        while remaining.len() >= 4 {
            let declared = u32::from_be_bytes(remaining[..4].try_into().unwrap()) as usize;
            assert!(
                remaining.len() >= 4 + declared,
                "frame {frame_count}: declared body {declared} > remaining bytes"
            );
            frame_count += 1;
            remaining = &remaining[4 + declared..];
        }
        assert!(
            frame_count > 1,
            "200 KiB payload must produce multiple frames (FRAG_HEADER + FRAG_CONT); \
             got {frame_count}"
        );
        // The fragment threshold is 64 KiB; ceil(200 KiB / 64 KiB) = 4 fragments
        // (the atom-cache header takes a small slice of the first chunk, so the
        // fourth fragment may carry the tail).
        assert!(
            frame_count >= 4,
            "200 KiB payload must produce >= 4 fragments; got {frame_count}"
        );

        // Feed all wire bytes into the receiver; it must reassemble and deliver
        // exactly one DistEvent::Message.
        let events = receiver.feed_bytes(&wire_bytes);
        let messages: Vec<_> = events
            .into_iter()
            .filter_map(|e| match e {
                DistEvent::Message(m) => Some(*m),
                _ => None,
            })
            .collect();

        assert_eq!(
            messages.len(),
            1,
            "reassembled fragment sequence must yield exactly one message"
        );

        match &messages[0] {
            DistMessage::Send { to, message, .. } => {
                assert_eq!(to.id(), to_pid.id(), "reassembled pid id must match");
                match message {
                    erly_etf::Term::Binary(bytes) => {
                        assert_eq!(
                            bytes.len(),
                            200 * 1024,
                            "reassembled binary must have the original length"
                        );
                        assert!(
                            bytes.iter().all(|&b| b == 0xAA),
                            "reassembled binary content must be intact"
                        );
                    }
                    other => panic!("expected Binary payload; got {other:?}"),
                }
            }
            other => panic!("expected DistMessage::Send; got {other:?}"),
        }
    }

    /// Two large messages sent on the same connection must carry distinct
    /// `seq_id` values so a receiver with both in-flight can reassemble them
    /// independently.
    ///
    /// OTP uses the sender PID as the sequence id; erly uses a monotonically
    /// incrementing u64 counter, which gives the same uniqueness guarantee
    /// within a connection lifetime. Per the distribution protocol, the
    /// `SequenceId` identifies the sequence of fragments that make up a single
    /// message.
    #[test]
    fn two_large_messages_have_distinct_seq_ids() {
        use erly_erldist::{Connection, DFlags, DistMessage, FRAGMENT_SIZE};

        let flags = DFlags::default();
        let mut conn = Connection::establish(flags, 1, 1);

        let large_payload = erly_etf::Term::Binary(vec![0xBBu8; FRAGMENT_SIZE + 1]);
        let to_pid = erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"test@localhost").unwrap(),
            7,
            0,
            1,
        );

        let make_msg = || DistMessage::Send {
            to: to_pid.clone(),
            message: large_payload.clone(),
            trace_token: None,
        };

        let wire_a = conn.send(make_msg()).expect("first encode must succeed");
        let wire_b = conn.send(make_msg()).expect("second encode must succeed");

        // Extract the seq_id from the first fragment of each message.
        // Frame layout: 4 bytes length + 1 byte VERSION_MAGIC + 1 byte tag +
        //               8 bytes seq_id + 8 bytes frag_id + body.
        // The tag is 'E' (69, DIST_FRAG_HEADER) for the first frame.
        fn extract_seq_id(wire: &[u8]) -> u64 {
            // Skip the 4-byte length prefix and the 2-byte [VERSION_MAGIC, tag].
            assert!(wire.len() >= 4 + 2 + 8, "wire too short to contain seq_id");
            u64::from_be_bytes(wire[6..14].try_into().unwrap())
        }

        let seq_a = extract_seq_id(&wire_a);
        let seq_b = extract_seq_id(&wire_b);
        assert_ne!(
            seq_a, seq_b,
            "two large messages must have distinct seq_ids; \
             both were {seq_a}"
        );
    }

    // -----------------------------------------------------------------------
    // DFLAG_ALIAS (op 33 / DOP_ALIAS_SEND)
    //
    // Verify that:
    //   1. DFLAG_ALIAS is present in default_dflags (both hidden and visible).
    //   2. AliasSend round-trips through erly's Connection codec.
    //
    // OTP citation: dist.h DFLAG_ALIAS = 0x8_0000_0000 (bit 35);
    //   `erts_dsig_send_msg`'s `is_external_ref(remote)` emit branch.
    // -----------------------------------------------------------------------

    /// `DFLAG_ALIAS` must appear in the advertised handshake flags.
    ///
    /// Without it, an OTP-24+ peer will not recognise the `DOP_ALIAS_SEND`
    /// (op 33) opcode path and `gen_server:call` / `rpc:call` alias-based
    /// replies from BEAM peers will be silently lost.
    ///
    /// OTP reference: `dist.h: DFLAG_ALIAS = 0x8_0000_0000`.
    #[test]
    fn default_dflags_includes_alias() {
        let hidden = default_dflags(false);
        assert!(
            hidden.contains(DFlag::Alias),
            "DFLAG_ALIAS must be advertised (hidden) -- \
             required for DOP_ALIAS_SEND delivery (gen_server:call replies)"
        );
        let visible = default_dflags(true);
        assert!(
            visible.contains(DFlag::Alias),
            "DFLAG_ALIAS must be advertised (visible) -- \
             toggling Published must not drop the Alias flag"
        );
    }

    /// `AliasSend` encodes to a single frame and decodes back to the same
    /// `DistMessage::AliasSend` with the original alias ref and payload intact.
    ///
    /// This verifies the erly wire codec is correctly wired: DistMessage::AliasSend
    /// round-trips through Connection::send + Connection::feed_bytes without mutation.
    ///
    /// OTP wire shape (op 33): `{33, FromPid, AliasRef}` + ETF payload.
    #[test]
    fn alias_send_encodes_and_decodes() {
        use erly_erldist::{Connection, DFlags, DistEvent, DistMessage};
        use erly_symbols::{Atom, Pid, Ref};

        // Both sides must negotiate DFLAG_ALIAS for the codec to accept op 33.
        let flags = DFlags::default();
        assert!(
            flags.contains(DFlag::Alias),
            "DFlags::default() must include DFLAG_ALIAS for this test"
        );

        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);

        let node = Atom::from_utf8(b"dream@host").unwrap();
        let from_pid = Pid::new(node.clone(), 1, 0, 1);
        let alias_ref = Ref::new(node.clone(), 1, &[42, 7, 3]).expect("valid ref");
        let payload = erly_etf::Term::Atom(Atom::from_utf8(b"hello").unwrap());

        let wire = sender
            .send(DistMessage::AliasSend {
                from: from_pid.clone(),
                alias: alias_ref.clone(),
                message: payload.clone(),
                trace_token: None,
            })
            .expect("AliasSend encode must succeed");

        // Feed the wire bytes to the receiver.
        let events = receiver.feed_bytes(&wire);
        let messages: Vec<DistMessage> = events
            .into_iter()
            .filter_map(|e| match e {
                DistEvent::Message(m) => Some(*m),
                _ => None,
            })
            .collect();

        assert_eq!(
            messages.len(),
            1,
            "exactly one DistMessage::AliasSend expected"
        );
        match &messages[0] {
            DistMessage::AliasSend {
                from,
                alias,
                message,
                trace_token,
            } => {
                assert_eq!(from.id(), from_pid.id(), "from pid id must survive codec");
                assert_eq!(
                    alias.ids(),
                    alias_ref.ids(),
                    "alias ref ids must survive codec"
                );
                assert_eq!(trace_token, &None, "no trace token in op-33 variant");
                match message {
                    erly_etf::Term::Atom(a) => {
                        assert_eq!(a.as_str(), "hello", "payload atom must survive codec")
                    }
                    other => panic!("expected Atom payload; got {other:?}"),
                }
            }
            other => panic!("expected DistMessage::AliasSend; got {other:?}"),
        }
    }

    /// `choose_alias_send_form` maps the peer's negotiated flags onto the OTP
    /// wire choice: every alias send to a `DFLAG_ALTACT_SIG` peer becomes
    /// `DOP_ALTACT_SIG_SEND`; a legacy `DFLAG_ALIAS` peer receives
    /// `DOP_ALIAS_SEND` (or a silent drop when neither flag is negotiated).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn alias_send_form_selection_matches_otp() {
        let altact = DFlags::from_bits(0).set(DFlag::AltactSig).set(DFlag::Alias);
        let alias_only = DFlags::from_bits(0).set(DFlag::Alias);
        let neither = DFlags::from_bits(0);

        // [priority] + DFLAG_ALTACT_SIG -> DOP_ALTACT_SIG_SEND w/ PRIO.
        assert_eq!(choose_alias_send_form(altact), AliasSendForm::Altact);
        // [priority] but no DFLAG_ALTACT_SIG -> fall back to the ordinary alias
        // send (priority bit dropped; OTP has no legacy wire form for it).
        assert_eq!(choose_alias_send_form(alias_only), AliasSendForm::Alias);
        // Neither flag negotiated -> silent drop, no wire send.
        assert_eq!(choose_alias_send_form(neither), AliasSendForm::Drop);
    }

    /// `choose_exit2_signal` (the `send_exit2` decision seam) picks the
    /// `DOP_PAYLOAD_EXIT2` variant (op 26) when the peer negotiated
    /// `DFLAG_EXIT_PAYLOAD` and the legacy `DOP_EXIT2` (op 8) otherwise.
    /// `dreamvm` advertises `DFLAG_EXIT_PAYLOAD` and the sender selects the
    /// variant from the negotiated flag, mirroring OTP's `erts_dsig_send_exit2`.
    #[test]
    fn exit2_signal_selection_matches_otp() {
        let from = ErlPid::new("dream@host".parse().unwrap(), 1, 0, 1);
        let to = ErlPid::new("otp@host".parse().unwrap(), 2, 0, 1);
        let reason = EtfTerm::Atom(Atom::from_utf8(b"kill").unwrap());

        assert!(matches!(
            choose_exit2_signal(true, from.clone(), to.clone(), reason.clone(), None),
            DistMessage::PayloadExit2 { .. }
        ));
        assert!(matches!(
            choose_exit2_signal(false, from, to, reason, None),
            DistMessage::Exit2 { .. }
        ));
    }

    /// The EEP-76 priority alias send `PeerConnection::send_alias` emits for the
    /// `Altact` case crosses the wire as `DOP_ALTACT_SIG_SEND` (op 37) with
    /// `FLG_ALIAS | FLG_PRIO` (0x05) and decodes back with `prio` set -- the
    /// receiver then delivers it as a priority message. Proves erly's
    /// codec (reused unchanged) carries the flag verbatim.
    #[test]
    fn priority_alias_send_sets_wire_prio_flag() {
        use erly_erldist::{AltactTarget, Connection, DFlags, DistEvent, DistMessage};
        use erly_symbols::{Atom, Pid, Ref};

        let flags = DFlags::default();
        assert!(
            flags.contains(DFlag::AltactSig),
            "DFlags::default() must negotiate DFLAG_ALTACT_SIG for op 37"
        );

        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);

        let node = Atom::from_utf8(b"dream@host").unwrap();
        let from_pid = Pid::new(node.clone(), 1, 0, 1);
        let alias_ref = Ref::new(node.clone(), 1, &[42, 7, 3]).expect("valid ref");
        let payload = erly_etf::Term::Atom(Atom::from_utf8(b"urgent").unwrap());

        let wire = sender
            .send(DistMessage::AltactSigSend {
                from: from_pid.clone(),
                to: AltactTarget::Alias(alias_ref.clone()),
                is_exit: false,
                prio: true,
                payload: payload.clone(),
                trace_token: None,
            })
            .expect("AltactSigSend encode must succeed");

        let messages: Vec<DistMessage> = receiver
            .feed_bytes(&wire)
            .into_iter()
            .filter_map(|e| match e {
                DistEvent::Message(m) => Some(*m),
                _ => None,
            })
            .collect();

        assert_eq!(messages.len(), 1, "exactly one AltactSigSend expected");
        match &messages[0] {
            DistMessage::AltactSigSend {
                from,
                to,
                is_exit,
                prio,
                ..
            } => {
                assert!(*prio, "the PRIO wire flag (0x01) must survive the codec");
                assert!(!*is_exit, "a priority alias SEND is not an exit signal");
                assert_eq!(from.id(), from_pid.id(), "from pid id must survive codec");
                match to {
                    AltactTarget::Alias(r) => {
                        assert_eq!(r.ids(), alias_ref.ids(), "alias ref ids must survive")
                    }
                    other => panic!("expected AltactTarget::Alias; got {other:?}"),
                }
            }
            other => panic!("expected DistMessage::AltactSigSend; got {other:?}"),
        }
    }

    /// EEP-76 `exit(RemotePriorityAlias, R, [priority])`: the frame
    /// `PeerConnection::send_exit2_alias` emits for a `[priority]` remote
    /// alias-exit is `DOP_ALTACT_SIG_SEND` (op 37) with
    /// `FLG_EXIT | FLG_ALIAS | FLG_PRIO` and survives the codec with both
    /// `is_exit` and `prio` set. The owning node downgrades the prio bit if the
    /// alias is not an active priority alias.
    #[test]
    fn priority_alias_exit_sets_wire_prio_and_exit_flags() {
        use erly_erldist::{AltactTarget, Connection, DFlags, DistEvent, DistMessage};
        use erly_symbols::{Atom, Pid, Ref};

        let flags = DFlags::default();
        assert!(
            flags.contains(DFlag::AltactSig),
            "DFlags::default() must negotiate DFLAG_ALTACT_SIG for op 37"
        );

        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);

        let node = Atom::from_utf8(b"dream@host").unwrap();
        let from_pid = Pid::new(node.clone(), 1, 0, 1);
        let alias_ref = Ref::new(node.clone(), 1, &[9, 8, 7]).expect("valid ref");
        // Exactly the frame `send_exit2_alias(.., priority = true)` builds.
        let payload = erly_etf::Term::Atom(Atom::from_utf8(b"shutdown").unwrap());

        let wire = sender
            .send(DistMessage::AltactSigSend {
                from: from_pid.clone(),
                to: AltactTarget::Alias(alias_ref.clone()),
                is_exit: true,
                prio: true,
                payload: payload.clone(),
                trace_token: None,
            })
            .expect("AltactSigSend exit encode must succeed");

        let messages: Vec<DistMessage> = receiver
            .feed_bytes(&wire)
            .into_iter()
            .filter_map(|e| match e {
                DistEvent::Message(m) => Some(*m),
                _ => None,
            })
            .collect();

        assert_eq!(messages.len(), 1, "exactly one AltactSigSend exit expected");
        match &messages[0] {
            DistMessage::AltactSigSend {
                from,
                to,
                is_exit,
                prio,
                ..
            } => {
                assert!(*is_exit, "the EXIT wire flag must survive the codec");
                assert!(*prio, "the PRIO wire flag must survive the codec");
                assert_eq!(from.id(), from_pid.id(), "from pid id must survive codec");
                match to {
                    AltactTarget::Alias(r) => {
                        assert_eq!(r.ids(), alias_ref.ids(), "alias ref ids must survive")
                    }
                    other => panic!("expected AltactTarget::Alias; got {other:?}"),
                }
            }
            other => panic!("expected DistMessage::AltactSigSend; got {other:?}"),
        }
    }
}
