//! Scheduler-facing distribution drive step.
//!
//! The scheduler owns process state and parks outbound distribution work on
//! typed queues. `DreamNode` owns peer connections. This module is the single
//! bridge between those owners: each drive step drains scheduler work in signal
//! order, polls peers into the scheduler inbox, and publishes node state back to
//! BEAM-facing registries.

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use dreamvm_distribution::term_conv::{
    SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession,
};

use dreamvm_process::{
    DistOutboxClaim, DistSendTarget, DistSignal, OffVmRemoteAction, PendingDistDemonitor,
    PendingDistExit, PendingDistGroupLeader, PendingDistLink, PendingDistLinkExit,
    PendingDistMonitor, PendingDistRelationshipNoproc, PendingDistSpawnLink,
    PendingDistSpawnMonitor, PendingDistSpawnReply, PendingDistSpawnRequest, PendingDistUnlink,
    PendingOffVmRemoteChannelDemonitor, PendingOffVmRemoteChannelMonitor,
};
use dreamvm_resources::{DistEvent, DistInboxSender, DistMonitorObject, DistMonitorRecipient};

use dreamvm_resources::{SelectedEtfExitEnvelope, SelectedEtfExitReason};
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::Pid as DreamPid;

use dreamvm_term::{DeferredMagicReferenceSave, OwnedTerm, Ref as DreamRef};

use erly_erldist::{
    EncodedEtfChunk, PreencodedEtfTerm, PreparedDistFrame, PreparedDistSend,
    PreparedDistSendFailureKind, PreparedDistSendTarget, PreparedDistSpawnReply,
    PreparedDistSpawnReplyFailureKind, PreparedDistSpawnRequest,
    PreparedDistSpawnRequestFailureKind, PreparedFrameAdmissionFailureKind,
    PreparedFrameCommitFailure, SpawnReplyFlags, SpawnResult,
};
use erly_symbols::NodeName;

use crate::selected_publication::{DeferredPublicationStep, publish_one_deferred};
use crate::{DreamNode, NodeCoordError};

fn quarantine_uncertain_connection(node: &mut DreamNode, peer: &NodeName, inbox: &DistInboxSender) {
    if let Err(error) = node.fail_uncertain_connection(peer, inbox) {
        tracing::warn!(
            %peer,
            %error,
            "dist: quarantined peer retains teardown for admission retry",
        );
    }
}

fn poll_read_window(
    has_runnable_work: bool,
    has_pollable_traps: bool,
    time_until_next_timer: Option<Duration>,
) -> Duration {
    if has_runnable_work || has_pollable_traps {
        return crate::node::BUSY_POLL_READ_WINDOW;
    }
    time_until_next_timer
        .map(|until| until.min(crate::node::POLL_READ_WINDOW))
        .unwrap_or(crate::node::POLL_READ_WINDOW)
}

#[derive(Clone, Copy)]
enum PeerReadPolicy {
    Adaptive,
    Fixed(Duration),
}

impl PeerReadPolicy {
    fn resolve(self, scheduler: &mut Scheduler, has_outbound_work: bool) -> Duration {
        match self {
            Self::Fixed(window) => window,
            Self::Adaptive => {
                let scheduler_has_work = scheduler.has_runnable_work();
                let has_pollable_traps = scheduler.has_pollable_traps();
                if has_outbound_work && !scheduler_has_work && !has_pollable_traps {
                    // Only an outbound head turn is waiting: it needs another
                    // drive call, not a peer read. Blocking a read window here
                    // delays the very turn that is pending.
                    return Duration::ZERO;
                }
                let has_runnable_work = has_outbound_work || scheduler_has_work;
                let time_until_next_timer = if has_runnable_work || has_pollable_traps {
                    None
                } else {
                    scheduler.time_until_next_timer()
                };
                poll_read_window(has_runnable_work, has_pollable_traps, time_until_next_timer)
            }
        }
    }
}

/// Scheduler-independent selected distribution send.
pub(crate) struct DetachedOwnedDistSend {
    target: dreamvm_process::DistSendTarget,
    from: DreamPid,
    original_connection_id: Option<u64>,
    payload: dreamvm_process::ResidentOwnedSendPayload,
    off_vm_call_ref: Option<DreamRef>,
    native_fiber_receipt: Option<(DreamRef, dreamvm_process::DirectoryGeneration)>,
}

struct SelectedEncodedOwnedSource {
    source: OwnedTerm,
    chunks: Vec<EncodedEtfChunk>,
    saves: Vec<DeferredMagicReferenceSave>,
}

struct SelectedSeqTokenParts {
    label: OwnedTerm,
    flags: i64,
    serial: i64,
    sender: dreamvm_resources::SeqTraceSender,
    last_count: i64,
}

struct SelectedSeqTokenEnvelope {
    label: OwnedTerm,
    prefix: Box<[u8]>,
    suffix: Box<[u8]>,
}

struct SelectedEncodedSeqToken {
    label: SelectedEncodedOwnedSource,
    prefix: Box<[u8]>,
    suffix: Box<[u8]>,
}

struct SelectedDistRetainedSources {
    message: OwnedTerm,
    token_label: Option<OwnedTerm>,
    message_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    token_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    retirement_incident: bool,
}

enum SelectedDistSendStage {
    Initial {
        message: OwnedTerm,
        token: Option<SelectedSeqTokenParts>,
    },
    EncodingMessage {
        peer: NodeName,
        wire_target: PreparedDistSendTarget,
        term_budget: usize,
        session: SelectedOwnedEtfEncodeSession,
        token: Option<SelectedSeqTokenEnvelope>,
    },
    EncodingTokenLabel {
        peer: NodeName,
        wire_target: PreparedDistSendTarget,
        message: SelectedEncodedOwnedSource,
        prefix: Box<[u8]>,
        suffix: Box<[u8]>,
        session: SelectedOwnedEtfEncodeSession,
    },
    Encoded {
        peer: NodeName,
        wire_target: PreparedDistSendTarget,
        message: SelectedEncodedOwnedSource,
        token: Option<SelectedEncodedSeqToken>,
    },
    FrameSource {
        peer: NodeName,
        send: PreparedDistSend,
        retained: SelectedDistRetainedSources,
    },
    Prepared {
        peer: NodeName,
        frame: PreparedDistFrame,
        retained: SelectedDistRetainedSources,
    },
    TerminalReceipt {
        admitted: bool,
    },
    Installed {
        peer: NodeName,
    },
}

/// One durable selected distribution FIFO head.
///
/// A BIF cannot reach a peer connection, so a remote-pid, `{Name, Node}`, or
/// remote-alias-ref target gets parked on the scheduler's outbound queue
/// instead of dropped. The drive cycle routes each such send through the
/// dist mesh, in the order its process produced it:
///
/// - `DistSendTarget::Pid { .. }` calls `DreamNode::send` with the frozen policy.
/// - `DistSendTarget::RegName{name, node}` -> resolve the two
///   `AtomIndex`es into `&str` and call `DreamNode::send_reg(&node_name,
///   &reg_name, &msg, &from)`.
/// - `DistSendTarget::AliasRef{alias, priority}` ->
///   `DreamNode::send_alias(&alias, &msg, &from, priority)` (emits
///   `DOP_ALIAS_SEND` op 33, or `DOP_ALTACT_SIG_SEND` op 37 with the PRIO
///   flag for an EEP-76 `[priority]` send to a `DFLAG_ALTACT_SIG` peer; the
///   peer resolves the alias in its local `alias_table`).
///
/// Every arm carries the sender's active seq_trace token, which `PendingDistSend`
/// captured at send time. It selects the `_TT` opcode (`DOP_SEND_TT` /
/// `DOP_SEND_SENDER_TT`, `DOP_REG_SEND_TT`, `DOP_ALIAS_SEND_TT`) or the op-37
/// `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` bit, matching the single `send_token`
/// decision `erts_dsig_send_msg` makes for all of them.
///
/// Routing failures are silenced per BEAM `!`-on-unreachable-peer
/// semantics: a closed link silently drops the message. Atom-resolution
/// failures are dropped for the same reason (a `{Name, Node}` target
/// whose atoms are not in the table cannot identify a real peer).
pub(crate) struct SelectedDistSendHead {
    token_generation: Option<dreamvm_process::SeqTraceGenerationStamp>,
    from: DreamPid,
    original_connection_id: Option<u64>,
    target: dreamvm_process::DistSendTarget,
    off_vm_call_ref: Option<DreamRef>,
    native_fiber_receipt: Option<(DreamRef, dreamvm_process::DirectoryGeneration)>,
    stage: Option<SelectedDistSendStage>,
}

struct SelectedDistSpawnWireIdentity {
    peer: NodeName,
    request_id: erly_symbols::Ref,
    from: erly_symbols::Pid,
    group_leader: erly_symbols::Pid,
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    arity: u32,
}

struct SelectedDistSpawnRetainedSources {
    options: OwnedTerm,
    arguments: OwnedTerm,
    token_label: Option<OwnedTerm>,
    token_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    option_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    argument_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    retirement_incident: bool,
}

enum SelectedDistSpawnStage {
    Initial {
        identity: SelectedDistSpawnWireIdentity,
        options: OwnedTerm,
        arguments: OwnedTerm,
    },
    EncodingToken {
        identity: SelectedDistSpawnWireIdentity,
        term_budget: usize,
        options: OwnedTerm,
        arguments: OwnedTerm,
        prefix: Box<[u8]>,
        suffix: Box<[u8]>,
        session: SelectedOwnedEtfEncodeSession,
    },
    EncodingOptions {
        identity: SelectedDistSpawnWireIdentity,
        token: Option<SelectedEncodedSeqToken>,
        term_budget: usize,
        arguments: OwnedTerm,
        session: SelectedOwnedEtfEncodeSession,
    },
    EncodingArguments {
        identity: SelectedDistSpawnWireIdentity,
        token: Option<SelectedEncodedSeqToken>,
        options: SelectedEncodedOwnedSource,
        session: SelectedOwnedEtfEncodeSession,
    },
    Encoded {
        identity: SelectedDistSpawnWireIdentity,
        token: Option<SelectedEncodedSeqToken>,
        options: SelectedEncodedOwnedSource,
        arguments: SelectedEncodedOwnedSource,
    },
    FrameSource {
        peer: NodeName,
        request: PreparedDistSpawnRequest,
        retained: SelectedDistSpawnRetainedSources,
    },
    Prepared {
        peer: NodeName,
        frame: PreparedDistFrame,
        retained: SelectedDistSpawnRetainedSources,
    },
    Installed {
        peer: NodeName,
    },
}

/// One durable selected distributed-spawn FIFO head.
pub(crate) struct SelectedDistSpawnHead {
    requester: DreamPid,
    request_ref: dreamvm_term::Ref,
    connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
    binding: Option<
        tokio::sync::oneshot::Receiver<dreamvm_node_substrate::SelectedDistSpawnConnectionBinding>,
    >,
    stage: Option<SelectedDistSpawnStage>,
    trace_token: Option<SelectedSeqTokenParts>,
    token_generation: Option<dreamvm_process::SeqTraceGenerationStamp>,
}

/// A claimed outbox signal, its send and spawn-link payloads detached.
pub(crate) type OutboundDistSignal = DistSignal<DetachedOwnedDistSend, DetachedDistSpawnLink>;

/// One scheduler's claimed outbox, its send and spawn-link payloads detached.
pub(crate) type DetachedDistOutboxClaim =
    DistOutboxClaim<DetachedOwnedDistSend, DetachedDistSpawnLink>;

/// The one durable, production-ordered ingress of outbound signals.
///
/// A claim is merged into the order its scheduler's processes committed the
/// signals, so draining it replays that order onto the wire, as OTP's single
/// per-connection queue does. A reverse-exit admission refusal parks the
/// signal it could not start in `retained_front`, which is drained first on
/// the next turn so nothing behind it overtakes.
pub(crate) struct OutboundDistIngress {
    claim: DetachedDistOutboxClaim,
    retained_front: Option<OutboundDistSignal>,
}

impl OutboundDistIngress {
    pub(crate) fn new(claim: DetachedDistOutboxClaim) -> Self {
        Self {
            claim,
            retained_front: None,
        }
    }

    fn next(&mut self) -> Option<OutboundDistSignal> {
        self.retained_front
            .take()
            .or_else(|| self.claim.next_signal())
    }

    fn retain_front(&mut self, signal: OutboundDistSignal) {
        assert!(
            self.retained_front.is_none(),
            "only the signal just taken from the ingress can be retained"
        );
        self.retained_front = Some(signal);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.retained_front.is_none() && self.claim.is_empty()
    }

    /// Withdraw the unstarted spawn requests, leaving every other signal in
    /// its place.
    fn take_spawn_requests(&mut self) -> Vec<PendingDistSpawnRequest> {
        self.claim
            .take_spawn_requests()
            .into_iter()
            .map(dreamvm_process::Stamped::into_entry)
            .collect()
    }
}

impl Drop for OutboundDistIngress {
    fn drop(&mut self) {
        while let Some(signal) = self.next() {
            if let DistSignal::SpawnRequest(request) = signal {
                retire_selected_dist_spawn_request(request);
            }
        }
    }
}

/// One peer's independent outbound signal lane.
pub(crate) struct PeerOutboundLane {
    pub(crate) peer: erly_symbols::Atom,
    pub(crate) head: Option<SelectedDistHead>,
    pub(crate) queue: VecDeque<OutboundDistSignal>,
}

/// The one outbound signal being driven, across bounded turns.
///
/// Sends, group-leader controls, spawn requests and spawn replies hold a
/// durable adapter write across turns; every other signal completes inline.
/// While a head is present, nothing behind it in the ingress may start.
// The sole in-flight head keeps its stage inline, so a retry cannot fail an
// allocation after the head was withdrawn.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedDistHead {
    Send(SelectedDistSendHead),
    GroupLeader(PendingDistGroupLeader),
    Spawn(SelectedDistSpawnHead),
    SpawnReply(SelectedDistSpawnReplyHead),
}

struct SelectedDistSpawnReplyRetainedSources {
    token_label: Option<OwnedTerm>,
    token_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    retirement_incident: bool,
}

enum SelectedDistSpawnReplyStage {
    Source(PendingDistSpawnReply),
    EncodingToken {
        entry: PendingDistSpawnReply,
        reply: PreparedDistSpawnReply,
        prefix: Box<[u8]>,
        suffix: Box<[u8]>,
        session: SelectedOwnedEtfEncodeSession,
    },
    FrameSource {
        entry: PendingDistSpawnReply,
        reply: PreparedDistSpawnReply,
        retained: SelectedDistSpawnReplyRetainedSources,
    },
    Prepared {
        entry: PendingDistSpawnReply,
        frame: PreparedDistFrame,
        retained: SelectedDistSpawnReplyRetainedSources,
    },
    Installed {
        peer: NodeName,
    },
}

/// Sole selected spawn-reply FIFO head.
pub(crate) struct SelectedDistSpawnReplyHead {
    stage: Option<SelectedDistSpawnReplyStage>,
    token: Option<SelectedSeqTokenParts>,
    token_generation: Option<dreamvm_process::SeqTraceGenerationStamp>,
}

impl SelectedDistSendHead {
    fn new(send: DetachedOwnedDistSend) -> Self {
        let DetachedOwnedDistSend {
            target,
            from,
            original_connection_id,
            payload,
            off_vm_call_ref,
            native_fiber_receipt,
        } = send;
        let (message, token) = payload.into_owned_parts();
        let token_generation = token.as_ref().and_then(|token| token.event_generation());
        let token = token.filter(|token| token.is_current()).map(|token| {
            let (label, flags, serial, sender, last_count) = token.into_wire_parts(from.clone());
            SelectedSeqTokenParts {
                label,
                flags,
                serial,
                sender,
                last_count,
            }
        });
        Self {
            from,
            target,
            original_connection_id,
            off_vm_call_ref,
            native_fiber_receipt,
            token_generation,
            stage: Some(SelectedDistSendStage::Initial { message, token }),
        }
    }

    fn stage_kind(&self) -> Option<std::mem::Discriminant<SelectedDistSendStage>> {
        self.stage.as_ref().map(std::mem::discriminant)
    }

    fn is_terminal_receipt(&self) -> bool {
        matches!(
            self.stage,
            Some(SelectedDistSendStage::TerminalReceipt { .. })
        )
    }

    fn is_encoding(&self) -> bool {
        matches!(
            self.stage,
            Some(
                SelectedDistSendStage::EncodingMessage { .. }
                    | SelectedDistSendStage::EncodingTokenLabel { .. }
            )
        )
    }

    fn drive(mut self, node: &mut DreamNode, scheduler: &mut Scheduler) -> SelectedDistHeadDrive {
        if !matches!(
            self.stage,
            Some(
                SelectedDistSendStage::Installed { .. }
                    | SelectedDistSendStage::TerminalReceipt { .. }
            )
        ) && self
            .native_fiber_receipt
            .as_ref()
            .is_some_and(|(receipt, generation)| {
                !scheduler.selected_dist_fiber_receipt_matches(&self.from, *generation, receipt)
            })
        {
            self.retire_uninstalled();
            return SelectedDistHeadDrive::Complete;
        }
        if let Some(alias) = self.off_vm_call_ref.as_ref()
            && !matches!(self.stage, Some(SelectedDistSendStage::Installed { .. }))
            && !scheduler.has_channel_alias(alias)
        {
            self.retire_uninstalled();
            return SelectedDistHeadDrive::Complete;
        }
        if !matches!(
            self.stage,
            Some(
                SelectedDistSendStage::Installed { .. }
                    | SelectedDistSendStage::TerminalReceipt { .. }
            )
        ) && self.original_connection_id.is_some_and(|original| {
            let peer = match &self.target {
                dreamvm_process::DistSendTarget::Pid { pid, .. } => pid.node_atom(),
                dreamvm_process::DistSendTarget::AliasRef { alias, .. } => alias.node_atom(),
                dreamvm_process::DistSendTarget::RegName { node, .. } => node.atom().clone(),
            };
            node.identity_domain()
                .connected_node_entry(&peer)
                .is_none_or(|current| u64::from(current.connection_id) != original)
        }) {
            // OTP dist.c drops an encoded send whose original connection died.
            // The accepted ordinary send succeeds; an off-VM call loses its server.
            self.retire_uninstalled();
            let _ = self.publish_native_fiber_receipt(node, scheduler, true);
            return self.complete_terminal_receipt(scheduler, "noconnection", true);
        }
        let stage = self
            .stage
            .take()
            .expect("a retained selected distribution head has one stage");
        let next = match stage {
            SelectedDistSendStage::Initial { message, token } => {
                let Some((peer, wire_target)) = selected_dist_wire_target(&self.target) else {
                    retire_selected_dist_initial(message, token);
                    return self.complete_off_vm_failure(scheduler, "noconnection");
                };
                let from = self.from.to_erly();
                let traced = token.is_some();
                let Ok((term_budget, connection_id)) =
                    node.selected_dist_send_term_budget(&peer, &from, &wire_target, traced)
                else {
                    retire_selected_dist_initial(message, token);
                    return self.complete_off_vm_failure(scheduler, "noconnection");
                };
                if self
                    .original_connection_id
                    .is_some_and(|original| original != connection_id)
                {
                    retire_selected_dist_initial(message, token);
                    let _ = self.publish_native_fiber_receipt(node, scheduler, true);
                    return self.complete_terminal_receipt(scheduler, "noconnection", true);
                }
                // A cold send selects the controller once, before encoding can yield.
                self.original_connection_id.get_or_insert(connection_id);
                let token = match token {
                    Some(token) => match selected_dist_token_envelope(token) {
                        Ok(token) => Some(token),
                        Err(token) => {
                            tracing::trace!(
                                target: "dreamvm_distribution::dist_send",
                                "selected distribution token envelope allocation rejected",
                            );
                            retire_selected_dist_initial(message, Some(token));
                            return self.complete_off_vm_failure(scheduler, "system_limit");
                        }
                    },
                    None => None,
                };
                let fixed_token_bytes = token
                    .as_ref()
                    .map(|token| token.prefix.len() + token.suffix.len())
                    .unwrap_or(0);
                let Some(message_budget) = term_budget.checked_sub(fixed_token_bytes) else {
                    retire_selected_dist_envelope(message, token);
                    return self.complete_off_vm_failure(scheduler, "system_limit");
                };
                SelectedDistSendStage::EncodingMessage {
                    peer,
                    wire_target,
                    term_budget,
                    session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                        message,
                        message_budget,
                    ),
                    token,
                }
            }
            SelectedDistSendStage::EncodingMessage {
                peer,
                wire_target,
                term_budget,
                session,
                token,
            } => match session.resume(SELECTED_DIST_ETF_WORK_BUDGET) {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    SelectedDistSendStage::EncodingMessage {
                        peer,
                        wire_target,
                        term_budget,
                        session,
                        token,
                    }
                }
                SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    mut session,
                    work_charged,
                    required,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    if session.reserve_work_capacity(required).is_err() {
                        let source = session.into_source();
                        retire_selected_owned(source);
                        if let Some(token) = token {
                            retire_selected_owned(token.label);
                        }
                        return self.complete_off_vm_failure(scheduler, "system_limit");
                    }
                    SelectedDistSendStage::EncodingMessage {
                        peer,
                        wire_target,
                        term_budget,
                        session,
                        token,
                    }
                }
                SelectedOwnedEtfEncodeProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    let message_wire_len = encoded.wire_len();
                    let (source, chunks, saves) = encoded.into_parts();
                    let message = SelectedEncodedOwnedSource {
                        source,
                        chunks,
                        saves,
                    };
                    match token {
                        Some(token) => {
                            let fixed = token.prefix.len() + token.suffix.len();
                            let Some(label_budget) = term_budget
                                .checked_sub(fixed)
                                .and_then(|remaining| remaining.checked_sub(message_wire_len))
                            else {
                                retire_selected_dist_encoded(message);
                                retire_selected_owned(token.label);
                                return self.complete_off_vm_failure(scheduler, "system_limit");
                            };
                            SelectedDistSendStage::EncodingTokenLabel {
                                peer,
                                wire_target,
                                message,
                                prefix: token.prefix,
                                suffix: token.suffix,
                                session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                                    token.label,
                                    label_budget,
                                ),
                            }
                        }
                        None => SelectedDistSendStage::Encoded {
                            peer,
                            wire_target,
                            message,
                            token: None,
                        },
                    }
                }
                SelectedOwnedEtfEncodeProgress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        %error,
                        "selected distribution payload rejected",
                    );
                    retire_selected_owned(source);
                    if let Some(token) = token {
                        retire_selected_owned(token.label);
                    }
                    return self.complete_off_vm_failure(scheduler, "system_limit");
                }
            },
            SelectedDistSendStage::EncodingTokenLabel {
                peer,
                wire_target,
                message,
                prefix,
                suffix,
                session,
            } => match session.resume(SELECTED_DIST_ETF_WORK_BUDGET) {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    SelectedDistSendStage::EncodingTokenLabel {
                        peer,
                        wire_target,
                        message,
                        prefix,
                        suffix,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    mut session,
                    work_charged,
                    required,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    if session.reserve_work_capacity(required).is_err() {
                        retire_selected_dist_encoded(message);
                        retire_selected_owned(session.into_source());
                        return self.complete_off_vm_failure(scheduler, "system_limit");
                    }
                    SelectedDistSendStage::EncodingTokenLabel {
                        peer,
                        wire_target,
                        message,
                        prefix,
                        suffix,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    let (source, chunks, saves) = encoded.into_parts();
                    SelectedDistSendStage::Encoded {
                        peer,
                        wire_target,
                        message,
                        token: Some(SelectedEncodedSeqToken {
                            label: SelectedEncodedOwnedSource {
                                source,
                                chunks,
                                saves,
                            },
                            prefix,
                            suffix,
                        }),
                    }
                }
                SelectedOwnedEtfEncodeProgress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        %error,
                        "selected distribution sequence token rejected",
                    );
                    retire_selected_dist_encoded(message);
                    retire_selected_owned(source);
                    return self.complete_off_vm_failure(scheduler, "system_limit");
                }
            },
            SelectedDistSendStage::Encoded {
                peer,
                wire_target,
                message,
                token,
            } => {
                let SelectedEncodedOwnedSource {
                    source: message_source,
                    chunks: message_chunks,
                    saves: message_saves,
                } = message;
                let message = match PreencodedEtfTerm::try_from_segments(message_chunks) {
                    Ok(message) => message,
                    Err(error) => {
                        let (_, chunks) = error.into_parts();
                        drop(chunks);
                        retire_selected_owned(message_source);
                        if let Some(token) = token {
                            retire_selected_dist_encoded(token.label);
                        }
                        return self.complete_off_vm_failure(scheduler, "system_limit");
                    }
                };
                let (trace_token, token_label, token_saves) = match token {
                    Some(token) => {
                        let SelectedEncodedOwnedSource {
                            source,
                            chunks,
                            saves,
                        } = token.label;
                        match PreencodedEtfTerm::try_from_wrapped_segments(
                            token.prefix,
                            chunks,
                            token.suffix,
                        ) {
                            Ok(token) => (Some(token), Some(source), saves),
                            Err(error) => {
                                let (_, prefix, chunks, suffix) = error.into_parts();
                                drop((message, prefix, chunks, suffix));
                                retire_selected_owned(message_source);
                                retire_selected_owned(source);
                                return self.complete_off_vm_failure(scheduler, "system_limit");
                            }
                        }
                    }
                    None => (None, None, Vec::new()),
                };
                let send =
                    PreparedDistSend::new(self.from.to_erly(), wire_target, trace_token, message);
                SelectedDistSendStage::FrameSource {
                    peer,
                    send,
                    retained: SelectedDistRetainedSources {
                        message: message_source,
                        token_label,
                        message_saves: message_saves.into_iter(),
                        token_saves: token_saves.into_iter(),
                        retirement_incident: false,
                    },
                }
            }
            SelectedDistSendStage::FrameSource {
                peer,
                send,
                retained,
            } => match node.prepare_selected_dist_send(&peer, send) {
                Ok(frame) => SelectedDistSendStage::Prepared {
                    peer,
                    frame,
                    retained,
                },
                Err(crate::node::SelectedNodePreparedSendFailure::NoConnection {
                    send, ..
                }) => {
                    drop(send);
                    retained.retire();
                    return self.complete_off_vm_failure(scheduler, "noconnection");
                }
                Err(crate::node::SelectedNodePreparedSendFailure::Frame(error)) => {
                    let (kind, send) = error.into_parts();
                    if kind == PreparedDistSendFailureKind::Allocation {
                        SelectedDistSendStage::FrameSource {
                            peer,
                            send,
                            retained,
                        }
                    } else {
                        drop(send);
                        retained.retire();
                        return self.complete_off_vm_failure(scheduler, "system_limit");
                    }
                }
            },
            SelectedDistSendStage::Prepared {
                peer,
                frame,
                mut retained,
            } => {
                let commit = node.commit_selected_dist_send(&peer, frame, &self.from, || {
                    if self
                        .token_generation
                        .as_ref()
                        .is_some_and(|stamp| !stamp.is_current())
                    {
                        return Err(SelectedDistPublicationFailure::More);
                    }
                    retained.publish_one_magic_reference()?;
                    if self
                        .token_generation
                        .as_ref()
                        .is_some_and(|stamp| !stamp.is_current())
                    {
                        return Err(SelectedDistPublicationFailure::More);
                    }
                    Ok(())
                });
                match commit {
                    Ok(()) => {
                        // Queue admission owns the original ACK boundary. A
                        // refused inbox admission keeps the exact receipt in
                        // the installed head for its existing retry branch.
                        let _ = self.publish_native_fiber_receipt(node, scheduler, true);
                        retained.retire();
                        SelectedDistSendStage::Installed { peer }
                    }
                    Err(crate::node::SelectedNodePreparedCommitFailure::NoConnection {
                        frame,
                        ..
                    }) => {
                        drop(frame);
                        retained.retire();
                        return self.complete_off_vm_failure(scheduler, "noconnection");
                    }
                    Err(crate::node::SelectedNodePreparedCommitFailure::Peer(failure)) => {
                        use dreamvm_distribution::SelectedPreparedSendCommitFailure as Failure;
                        match failure {
                            Failure::Routability { frame, .. } => {
                                drop(frame);
                                retained.retire();
                                return self.complete_off_vm_failure(scheduler, "noconnection");
                            }
                            Failure::BackpressureStorage { frame } => {
                                SelectedDistSendStage::Prepared {
                                    peer,
                                    frame,
                                    retained,
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Admission(error)) => {
                                let (kind, frame) = error.into_parts();
                                if matches!(
                                    kind,
                                    PreparedFrameAdmissionFailureKind::QueueBusy { .. }
                                ) {
                                    SelectedDistSendStage::Prepared {
                                        peer,
                                        frame,
                                        retained,
                                    }
                                } else {
                                    drop(frame);
                                    retained.retire();
                                    return self.complete_off_vm_failure(scheduler, "system_limit");
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::More,
                                frame,
                            }) => {
                                if self
                                    .token_generation
                                    .as_ref()
                                    .is_some_and(|stamp| !stamp.is_current())
                                {
                                    let mut frame = frame;
                                    retained.discard_obsolete_token(
                                        frame.take_trace_token_before_write(),
                                    );
                                    self.token_generation = None;
                                    SelectedDistSendStage::Prepared {
                                        peer,
                                        frame,
                                        retained,
                                    }
                                } else {
                                    SelectedDistSendStage::Prepared {
                                        peer,
                                        frame,
                                        retained,
                                    }
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::Terminal { incident },
                                frame,
                            }) => {
                                drop(frame);
                                retained.retirement_incident |= incident;
                                retained.retire();
                                return self.complete_off_vm_failure(scheduler, "system_limit");
                            }
                            Failure::Installed(error) => {
                                // Transport failure follows accepted enqueue;
                                // the ordinary sender still receives admission.
                                let _ = self.publish_native_fiber_receipt(node, scheduler, true);
                                let inbox = scheduler.dist_inbox_sender();
                                quarantine_uncertain_connection(node, &peer, &inbox);
                                tracing::trace!(
                                    target: "dreamvm_distribution::dist_send",
                                    %error,
                                    "selected distribution frame installed before transport failure; peer retired",
                                );
                                retained.retire();
                                return self.complete_terminal_receipt(
                                    scheduler,
                                    "noconnection",
                                    true,
                                );
                            }
                        }
                    }
                }
            }
            SelectedDistSendStage::TerminalReceipt { admitted } => {
                if self.publish_native_fiber_receipt(node, scheduler, admitted) {
                    return SelectedDistHeadDrive::Complete;
                }
                SelectedDistSendStage::TerminalReceipt { admitted }
            }
            SelectedDistSendStage::Installed { peer } => {
                if !self.publish_native_fiber_receipt(node, scheduler, true) {
                    self.stage = Some(SelectedDistSendStage::Installed { peer });
                    return SelectedDistHeadDrive::Pending(self);
                }
                if node.selected_dist_send_installed_pending(&peer) {
                    SelectedDistSendStage::Installed { peer }
                } else {
                    return SelectedDistHeadDrive::Complete;
                }
            }
        };
        self.stage = Some(next);
        SelectedDistHeadDrive::Pending(self)
    }

    fn complete_off_vm_failure(
        self,
        scheduler: &mut Scheduler,
        reason: &'static str,
    ) -> SelectedDistHeadDrive {
        self.complete_terminal_receipt(scheduler, reason, false)
    }

    fn complete_terminal_receipt(
        mut self,
        scheduler: &mut Scheduler,
        reason: &'static str,
        admitted: bool,
    ) -> SelectedDistHeadDrive {
        if let Some(alias) = self.off_vm_call_ref.as_ref() {
            scheduler
                .dist_outbox()
                .complete_channel_alias_server_down_owned(
                    alias,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
                );
        }
        if self.native_fiber_receipt.is_some() {
            self.stage = Some(SelectedDistSendStage::TerminalReceipt { admitted });
            SelectedDistHeadDrive::Pending(self)
        } else {
            SelectedDistHeadDrive::Complete
        }
    }

    fn publish_native_fiber_receipt(
        &mut self,
        node: &mut DreamNode,
        scheduler: &Scheduler,
        admitted: bool,
    ) -> bool {
        let Some((receipt, generation)) = self.native_fiber_receipt.as_ref() else {
            return true;
        };
        if !scheduler.selected_dist_fiber_receipt_matches(&self.from, *generation, receipt) {
            self.native_fiber_receipt = None;
            return true;
        }
        let inbox = scheduler.dist_inbox_sender();
        // The original controller events precede the ACK in this same FIFO.
        node.drain_busy_dist_suspends(&inbox);
        if inbox
            .try_push_one(DistEvent::NativeFiberSendComplete {
                sender: self.from.clone(),
                receipt: receipt.clone(),
                admitted,
            })
            .is_err()
        {
            return false;
        }
        self.native_fiber_receipt = None;
        true
    }

    fn new_terminal(send: DetachedOwnedDistSend) -> Self {
        let DetachedOwnedDistSend {
            target,
            from,
            original_connection_id,
            payload,
            off_vm_call_ref,
            native_fiber_receipt,
        } = send;
        let (message, token) = payload.into_owned_parts();
        // Terminal teardown does not publish a token event. Keep even a stale
        // token's original label until explicit independent source retirement.
        let token = token.map(|token| {
            let (label, flags, serial, sender, last_count) = token.into_wire_parts(from.clone());
            SelectedSeqTokenParts {
                label,
                flags,
                serial,
                sender,
                last_count,
            }
        });
        Self {
            token_generation: None,
            from,
            original_connection_id,
            target,
            off_vm_call_ref,
            native_fiber_receipt,
            stage: Some(SelectedDistSendStage::Initial { message, token }),
        }
    }

    fn retire_terminal(mut self, node: &mut DreamNode, scheduler: &mut Scheduler) -> Option<Self> {
        let admitted = match self.stage.as_ref() {
            Some(SelectedDistSendStage::Installed { .. }) => {
                self.stage = None;
                true
            }
            Some(SelectedDistSendStage::TerminalReceipt { admitted }) => *admitted,
            _ => {
                self.retire_uninstalled();
                self.original_connection_id.is_some()
            }
        };
        if let Some(alias) = self.off_vm_call_ref.take() {
            scheduler
                .dist_outbox()
                .complete_channel_alias_server_down_owned(
                    &alias,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("noconnection")),
                );
        }
        if self.publish_native_fiber_receipt(node, scheduler, admitted) {
            None
        } else {
            self.stage = Some(SelectedDistSendStage::TerminalReceipt { admitted });
            Some(self)
        }
    }

    fn retire_uninstalled(&mut self) {
        let Some(stage) = self.stage.take() else {
            return;
        };
        match stage {
            SelectedDistSendStage::Initial { message, token } => {
                retire_selected_dist_initial(message, token)
            }
            SelectedDistSendStage::EncodingMessage { session, token, .. } => {
                retire_selected_owned(session.into_source());
                if let Some(token) = token {
                    retire_selected_owned(token.label);
                }
            }
            SelectedDistSendStage::EncodingTokenLabel {
                message, session, ..
            } => {
                retire_selected_dist_encoded(message);
                retire_selected_owned(session.into_source());
            }
            SelectedDistSendStage::Encoded { message, token, .. } => {
                retire_selected_dist_encoded(message);
                if let Some(token) = token {
                    retire_selected_dist_encoded(token.label);
                }
            }
            SelectedDistSendStage::FrameSource { send, retained, .. } => {
                drop(send);
                retained.retire();
            }
            SelectedDistSendStage::Prepared {
                frame, retained, ..
            } => {
                drop(frame);
                retained.retire();
            }
            SelectedDistSendStage::TerminalReceipt { .. } => {}
            SelectedDistSendStage::Installed { .. } => {
                unreachable!("an installed distribution head cannot retire as unpublished")
            }
        }
    }
}

impl SelectedDistSpawnHead {
    fn new(request: PendingDistSpawnRequest) -> Self {
        let PendingDistSpawnRequest {
            connection_epoch,
            target_node,
            from,
            group_leader,
            module,
            function,
            arity,
            args,
            request_ref,
            options,
            trace_token,
        } = request;
        let token_generation = trace_token
            .as_ref()
            .and_then(|token| token.event_generation());
        let trace_token = trace_token.filter(|token| token.is_current()).map(|token| {
            let (label, flags, serial, sender, last_count) = token.into_wire_parts(from.clone());
            SelectedSeqTokenParts {
                label,
                flags,
                serial,
                sender,
                last_count,
            }
        });
        let identity = SelectedDistSpawnWireIdentity {
            peer: target_node,
            request_id: request_ref.to_erly(),
            from: from.to_erly(),
            group_leader: group_leader.to_erly(),
            module,
            function,
            arity,
        };
        Self {
            connection_epoch,
            trace_token,
            token_generation,
            requester: from,
            request_ref,
            binding: None,
            stage: Some(SelectedDistSpawnStage::Initial {
                identity,
                options,
                arguments: args,
            }),
        }
    }

    fn drive(mut self, node: &mut DreamNode, scheduler: &mut Scheduler) -> SelectedDistSpawnDrive {
        let stage_ref = self
            .stage
            .as_ref()
            .expect("a selected spawn retains its stage");
        if !matches!(stage_ref, SelectedDistSpawnStage::Installed { .. }) {
            let peer = match stage_ref {
                SelectedDistSpawnStage::Initial { identity, .. }
                | SelectedDistSpawnStage::EncodingToken { identity, .. }
                | SelectedDistSpawnStage::EncodingOptions { identity, .. }
                | SelectedDistSpawnStage::EncodingArguments { identity, .. }
                | SelectedDistSpawnStage::Encoded { identity, .. } => &identity.peer,
                SelectedDistSpawnStage::FrameSource { peer, .. }
                | SelectedDistSpawnStage::Prepared { peer, .. } => peer,
                SelectedDistSpawnStage::Installed { .. } => unreachable!(),
            };
            let Some(current) = node.selected_dist_spawn_connection_epoch(peer) else {
                return self.fail_noconnection(scheduler);
            };
            if let Some(bound) = &self.connection_epoch {
                if bound != &current {
                    return self.fail_noconnection(scheduler);
                }
            } else {
                self.connection_epoch = Some(current);
            }
            if self.binding.is_none() {
                let (reply, receiver) = tokio::sync::oneshot::channel();
                let query = dreamvm_node_substrate::SubstrateQuery::BindDistSpawnConnection {
                    requester: self.requester.clone(),
                    request_ref: self.request_ref.clone(),
                    epoch: self
                        .connection_epoch
                        .as_ref()
                        .expect("original epoch bound")
                        .clone(),
                    reply: reply.into(),
                };
                if scheduler.substrate_query_sender().send(query).is_ok() {
                    self.binding = Some(receiver);
                    scheduler.scheduler_inbox_notify().notify_one();
                }
                return SelectedDistSpawnDrive::Pending(self);
            }
            let binding = self
                .binding
                .as_mut()
                .expect("original binding wait")
                .try_recv();
            match binding {
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    return SelectedDistSpawnDrive::Pending(self);
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    // A moving or closing route can discard a query. Only the
                    // original owner may classify this exact ref as retired.
                    self.binding = None;
                    return SelectedDistSpawnDrive::Pending(self);
                }
                Ok(dreamvm_node_substrate::SelectedDistSpawnConnectionBinding::Bound) => {
                    self.binding = None;
                    // The receipt can arrive after a reconnect. It grants no
                    // authority over a replacement connection incarnation.
                    if node.selected_dist_spawn_connection_epoch(peer).as_ref()
                        != self.connection_epoch.as_ref()
                    {
                        return self.fail_noconnection(scheduler);
                    }
                }
                Ok(dreamvm_node_substrate::SelectedDistSpawnConnectionBinding::Retired) => {
                    if scheduler
                        .retire_uninstalled_dist_spawn_request(&self.requester, &self.request_ref)
                    {
                        tracing::error!(
                            target: "dreamvm_distribution::dist_spawn_request",
                            "contained uninstalled spawn cleanup retirement incident",
                        );
                    }
                    return SelectedDistSpawnDrive::Complete;
                }
                Ok(dreamvm_node_substrate::SelectedDistSpawnConnectionBinding::Changed) => {
                    return self.fail_noconnection(scheduler);
                }
            }
        }
        let stage = self
            .stage
            .take()
            .expect("a retained selected dist-spawn head has one stage");
        let next = match stage {
            SelectedDistSpawnStage::Initial {
                identity,
                options,
                arguments,
            } => {
                let term_budget = match node.selected_dist_spawn_request_term_budget(
                    &identity.peer,
                    &identity.request_id,
                    &identity.from,
                    &identity.group_leader,
                    &identity.module,
                    &identity.function,
                    identity.arity,
                ) {
                    Ok(budget) => budget,
                    Err(error) => {
                        tracing::trace!(
                            target: "dreamvm_distribution::dist_spawn_request",
                            peer = %identity.peer,
                            ?error,
                            "selected distribution spawn budget rejected",
                        );
                        retire_selected_dist_spawn_initial(options, arguments);
                        return self.fail_noconnection(scheduler);
                    }
                };
                if let Some(token) = self.trace_token.take() {
                    match selected_dist_token_envelope(token) {
                        Ok(token) => {
                            let wrapper_len = token.prefix.len().checked_add(token.suffix.len());
                            let Some(label_budget) =
                                wrapper_len.and_then(|len| term_budget.checked_sub(len))
                            else {
                                retire_selected_dist_spawn_initial(options, arguments);
                                retire_selected_owned(token.label);
                                return self.fail_noconnection(scheduler);
                            };
                            SelectedDistSpawnStage::EncodingToken {
                                identity,
                                term_budget,
                                options,
                                arguments,
                                prefix: token.prefix,
                                suffix: token.suffix,
                                session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                                    token.label,
                                    label_budget,
                                ),
                            }
                        }
                        Err(token) => {
                            self.trace_token = Some(token);
                            SelectedDistSpawnStage::Initial {
                                identity,
                                options,
                                arguments,
                            }
                        }
                    }
                } else {
                    SelectedDistSpawnStage::EncodingOptions {
                        identity,
                        token: None,
                        term_budget,
                        arguments,
                        session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                            options,
                            term_budget,
                        ),
                    }
                }
            }
            SelectedDistSpawnStage::EncodingToken {
                identity,
                term_budget,
                options,
                arguments,
                prefix,
                suffix,
                session,
            } => match session.resume(SELECTED_DIST_ETF_WORK_BUDGET) {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    SelectedDistSpawnStage::EncodingToken {
                        identity,
                        term_budget,
                        options,
                        arguments,
                        prefix,
                        suffix,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    mut session,
                    work_charged,
                    required,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    if session.reserve_work_capacity(required).is_err() {
                        retire_selected_owned(session.into_source());
                        retire_selected_dist_spawn_initial(options, arguments);
                        return self.fail_noconnection(scheduler);
                    }
                    SelectedDistSpawnStage::EncodingToken {
                        identity,
                        term_budget,
                        options,
                        arguments,
                        prefix,
                        suffix,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    let token_len = encoded
                        .wire_len()
                        .checked_add(prefix.len())
                        .and_then(|len| len.checked_add(suffix.len()));
                    let Some(remaining) = token_len.and_then(|len| term_budget.checked_sub(len))
                    else {
                        let (source, ..) = encoded.into_parts();
                        retire_selected_owned(source);
                        retire_selected_dist_spawn_initial(options, arguments);
                        return self.fail_noconnection(scheduler);
                    };
                    let (source, chunks, saves) = encoded.into_parts();
                    let token = Some(SelectedEncodedSeqToken {
                        label: SelectedEncodedOwnedSource {
                            source,
                            chunks,
                            saves,
                        },
                        prefix,
                        suffix,
                    });
                    SelectedDistSpawnStage::EncodingOptions {
                        identity,
                        token,
                        term_budget: remaining,
                        arguments,
                        session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                            options, remaining,
                        ),
                    }
                }
                SelectedOwnedEtfEncodeProgress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    tracing::trace!(target: "dreamvm_distribution::dist_spawn_request", %error, "selected spawn token encoding rejected");
                    retire_selected_owned(source);
                    retire_selected_dist_spawn_initial(options, arguments);
                    return self.fail_noconnection(scheduler);
                }
            },
            SelectedDistSpawnStage::EncodingOptions {
                identity,
                token,
                term_budget,
                arguments,
                session,
            } => match session.resume(SELECTED_DIST_ETF_WORK_BUDGET) {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    SelectedDistSpawnStage::EncodingOptions {
                        identity,
                        token,
                        term_budget,
                        arguments,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    mut session,
                    work_charged,
                    required,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    if session.reserve_work_capacity(required).is_err() {
                        retire_selected_dist_spawn_initial(session.into_source(), arguments);
                        retire_selected_spawn_encoded_token(token);
                        return self.fail_noconnection(scheduler);
                    }
                    SelectedDistSpawnStage::EncodingOptions {
                        identity,
                        token,
                        term_budget,
                        arguments,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    let option_wire_len = encoded.wire_len();
                    let (source, chunks, saves) = encoded.into_parts();
                    let options = SelectedEncodedOwnedSource {
                        source,
                        chunks,
                        saves,
                    };
                    let Some(argument_budget) = term_budget.checked_sub(option_wire_len) else {
                        retire_selected_dist_encoded(options);
                        retire_selected_owned(arguments);
                        retire_selected_spawn_encoded_token(token);
                        return self.fail_noconnection(scheduler);
                    };
                    SelectedDistSpawnStage::EncodingArguments {
                        identity,
                        token,
                        options,
                        session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                            arguments,
                            argument_budget,
                        ),
                    }
                }
                SelectedOwnedEtfEncodeProgress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_spawn_request",
                        %error,
                        "selected distribution spawn options rejected",
                    );
                    retire_selected_dist_spawn_initial(source, arguments);
                    retire_selected_spawn_encoded_token(token);
                    return self.fail_noconnection(scheduler);
                }
            },
            SelectedDistSpawnStage::EncodingArguments {
                identity,
                token,
                options,
                session,
            } => match session.resume(SELECTED_DIST_ETF_WORK_BUDGET) {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    SelectedDistSpawnStage::EncodingArguments {
                        identity,
                        token,
                        options,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    mut session,
                    work_charged,
                    required,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    if session.reserve_work_capacity(required).is_err() {
                        retire_selected_dist_encoded(options);
                        retire_selected_owned(session.into_source());
                        retire_selected_spawn_encoded_token(token);
                        return self.fail_noconnection(scheduler);
                    }
                    SelectedDistSpawnStage::EncodingArguments {
                        identity,
                        token,
                        options,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    let (source, chunks, saves) = encoded.into_parts();
                    SelectedDistSpawnStage::Encoded {
                        identity,
                        token,
                        options,
                        arguments: SelectedEncodedOwnedSource {
                            source,
                            chunks,
                            saves,
                        },
                    }
                }
                SelectedOwnedEtfEncodeProgress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_spawn_request",
                        %error,
                        "selected distribution spawn arguments rejected",
                    );
                    retire_selected_dist_encoded(options);
                    retire_selected_owned(source);
                    retire_selected_spawn_encoded_token(token);
                    return self.fail_noconnection(scheduler);
                }
            },
            SelectedDistSpawnStage::Encoded {
                identity,
                token,
                options,
                arguments,
            } => {
                let SelectedEncodedOwnedSource {
                    source: option_source,
                    chunks: option_chunks,
                    saves: option_saves,
                } = options;
                let options = match PreencodedEtfTerm::try_from_segments(option_chunks) {
                    Ok(options) => options,
                    Err(error) => {
                        let (_, chunks) = error.into_parts();
                        drop(chunks);
                        retire_selected_owned(option_source);
                        retire_selected_dist_encoded(arguments);
                        retire_selected_spawn_encoded_token(token);
                        return self.fail_noconnection(scheduler);
                    }
                };
                let SelectedEncodedOwnedSource {
                    source: argument_source,
                    chunks: argument_chunks,
                    saves: argument_saves,
                } = arguments;
                let arguments = match PreencodedEtfTerm::try_from_segments(argument_chunks) {
                    Ok(arguments) => arguments,
                    Err(error) => {
                        let (_, chunks) = error.into_parts();
                        drop((options, chunks));
                        retire_selected_owned(option_source);
                        retire_selected_owned(argument_source);
                        retire_selected_spawn_encoded_token(token);
                        return self.fail_noconnection(scheduler);
                    }
                };
                let SelectedDistSpawnWireIdentity {
                    peer,
                    request_id,
                    from,
                    group_leader,
                    module,
                    function,
                    arity,
                } = identity;
                let (trace_token, token_label, token_saves) = match token {
                    Some(token) => {
                        let SelectedEncodedOwnedSource {
                            source,
                            chunks,
                            saves,
                        } = token.label;
                        match PreencodedEtfTerm::try_from_wrapped_segments(
                            token.prefix,
                            chunks,
                            token.suffix,
                        ) {
                            Ok(token) => (Some(token), Some(source), saves),
                            Err(error) => {
                                let (_, prefix, chunks, suffix) = error.into_parts();
                                drop((options, arguments, prefix, chunks, suffix));
                                retire_selected_owned(option_source);
                                retire_selected_owned(argument_source);
                                retire_selected_owned(source);
                                return self.fail_noconnection(scheduler);
                            }
                        }
                    }
                    None => (None, None, Vec::new()),
                };
                let request = PreparedDistSpawnRequest::new(
                    request_id,
                    from,
                    group_leader,
                    module,
                    function,
                    arity,
                    options,
                    arguments,
                );
                let request = if let Some(token) = trace_token {
                    request.with_trace_token(token)
                } else {
                    request
                };
                SelectedDistSpawnStage::FrameSource {
                    peer,
                    request,
                    retained: SelectedDistSpawnRetainedSources {
                        options: option_source,
                        arguments: argument_source,
                        token_label,
                        token_saves: token_saves.into_iter(),
                        option_saves: option_saves.into_iter(),
                        argument_saves: argument_saves.into_iter(),
                        retirement_incident: false,
                    },
                }
            }
            SelectedDistSpawnStage::FrameSource {
                peer,
                request,
                retained,
            } => match node.prepare_selected_dist_spawn_request(
                &peer,
                self.connection_epoch
                    .as_ref()
                    .expect("the original epoch is bound"),
                request,
            ) {
                Ok(frame) => SelectedDistSpawnStage::Prepared {
                    peer,
                    frame,
                    retained,
                },
                Err(crate::node::SelectedNodePreparedSpawnRequestFailure::NoConnection {
                    request,
                    ..
                }) => {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_spawn_request",
                        %peer,
                        "selected distribution spawn frame lost its connection",
                    );
                    drop(request);
                    retained.retire();
                    return self.fail_noconnection(scheduler);
                }
                Err(crate::node::SelectedNodePreparedSpawnRequestFailure::Frame(error)) => {
                    let (kind, request) = error.into_parts();
                    if kind == PreparedDistSpawnRequestFailureKind::Allocation {
                        SelectedDistSpawnStage::FrameSource {
                            peer,
                            request,
                            retained,
                        }
                    } else {
                        tracing::trace!(
                            target: "dreamvm_distribution::dist_spawn_request",
                            %peer,
                            ?kind,
                            "selected distribution spawn frame rejected",
                        );
                        drop(request);
                        retained.retire();
                        return self.fail_noconnection(scheduler);
                    }
                }
            },
            SelectedDistSpawnStage::Prepared {
                peer,
                frame,
                mut retained,
            } => {
                let commit = node.commit_selected_dist_spawn_request(
                    &peer,
                    self.connection_epoch
                        .as_ref()
                        .expect("the original epoch is bound"),
                    frame,
                    &self.requester,
                    || {
                        if self
                            .token_generation
                            .as_ref()
                            .is_some_and(|stamp| !stamp.is_current())
                        {
                            return Err(SelectedDistPublicationFailure::More);
                        }
                        retained.publish_one_magic_reference()?;
                        if self
                            .token_generation
                            .as_ref()
                            .is_some_and(|stamp| !stamp.is_current())
                        {
                            return Err(SelectedDistPublicationFailure::More);
                        }
                        Ok(())
                    },
                );
                match commit {
                    Ok(()) => {
                        tracing::trace!(
                            target: "dreamvm_distribution::dist_spawn_request",
                            %peer,
                            request_ref = ?self.request_ref,
                            "selected distribution spawn frame admitted",
                        );
                        retained.retire();
                        SelectedDistSpawnStage::Installed { peer }
                    }
                    Err(crate::node::SelectedNodePreparedCommitFailure::NoConnection {
                        frame,
                        ..
                    }) => {
                        drop(frame);
                        retained.retire();
                        return self.fail_noconnection(scheduler);
                    }
                    Err(crate::node::SelectedNodePreparedCommitFailure::Peer(failure)) => {
                        use dreamvm_distribution::SelectedPreparedSendCommitFailure as Failure;
                        match failure {
                            Failure::Routability { frame, .. } => {
                                drop(frame);
                                retained.retire();
                                return self.fail_noconnection(scheduler);
                            }
                            Failure::BackpressureStorage { frame } => {
                                SelectedDistSpawnStage::Prepared {
                                    peer,
                                    frame,
                                    retained,
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Admission(error)) => {
                                let (kind, frame) = error.into_parts();
                                if matches!(
                                    kind,
                                    PreparedFrameAdmissionFailureKind::QueueBusy { .. }
                                ) {
                                    SelectedDistSpawnStage::Prepared {
                                        peer,
                                        frame,
                                        retained,
                                    }
                                } else {
                                    drop(frame);
                                    retained.retire();
                                    return self.fail_noconnection(scheduler);
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::More,
                                frame,
                            }) => {
                                if self
                                    .token_generation
                                    .as_ref()
                                    .is_some_and(|stamp| !stamp.is_current())
                                {
                                    let mut frame = frame;
                                    retained.discard_obsolete_token(
                                        frame.take_trace_token_before_write(),
                                    );
                                    self.token_generation = None;
                                    SelectedDistSpawnStage::Prepared {
                                        peer,
                                        frame,
                                        retained,
                                    }
                                } else {
                                    SelectedDistSpawnStage::Prepared {
                                        peer,
                                        frame,
                                        retained,
                                    }
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::Terminal { incident },
                                frame,
                            }) => {
                                drop(frame);
                                retained.retirement_incident |= incident;
                                retained.retire();
                                return self.fail_noconnection(scheduler);
                            }
                            Failure::Installed(error) => {
                                let inbox = scheduler.dist_inbox_sender();
                                quarantine_uncertain_connection(node, &peer, &inbox);
                                tracing::trace!(
                                    target: "dreamvm_distribution::dist_spawn_request",
                                    %error,
                                    "selected spawn frame installed before transport failure; peer retired",
                                );
                                retained.retire();
                                return self.fail_noconnection(scheduler);
                            }
                        }
                    }
                }
            }
            SelectedDistSpawnStage::Installed { peer } => {
                if node.selected_dist_send_installed_pending(&peer) {
                    SelectedDistSpawnStage::Installed { peer }
                } else {
                    return SelectedDistSpawnDrive::Complete;
                }
            }
        };
        self.stage = Some(next);
        SelectedDistSpawnDrive::Pending(self)
    }

    fn fail_noconnection(self, scheduler: &mut Scheduler) -> SelectedDistSpawnDrive {
        tracing::trace!(
            target: "dreamvm_distribution::dist_spawn_request",
            requester = ?self.requester,
            request_ref = ?self.request_ref,
            "selected distribution spawn synthesizes noconnection",
        );
        // Pids and references are canonical scalar identities. Clone them out
        // because this durable head implements Drop to retire an unfinished
        // owned payload, even though this terminal has already consumed it.
        deliver_noconnection_spawn_reply(
            self.requester.clone(),
            self.request_ref.clone(),
            scheduler,
        );
        SelectedDistSpawnDrive::Complete
    }
}

impl Drop for SelectedDistSpawnHead {
    fn drop(&mut self) {
        if let Some(token) = self.trace_token.take()
            && retire_selected_owned(token.label)
        {
            tracing::error!(target: "dreamvm_distribution::dist_spawn_request", "contained spawn token retirement panic");
        }
        let Some(stage) = self.stage.take() else {
            return;
        };
        match stage {
            SelectedDistSpawnStage::Initial {
                options, arguments, ..
            } => retire_selected_dist_spawn_initial(options, arguments),
            SelectedDistSpawnStage::EncodingToken {
                options,
                arguments,
                session,
                ..
            } => {
                retire_selected_dist_spawn_initial(options, arguments);
                retire_selected_owned(session.into_source());
            }
            SelectedDistSpawnStage::EncodingOptions {
                arguments,
                session,
                token,
                ..
            } => {
                retire_selected_spawn_encoded_token(token);
                retire_selected_dist_spawn_initial(session.into_source(), arguments);
            }
            SelectedDistSpawnStage::EncodingArguments {
                options,
                session,
                token,
                ..
            } => {
                retire_selected_spawn_encoded_token(token);
                retire_selected_dist_encoded(options);
                retire_selected_owned(session.into_source());
            }
            SelectedDistSpawnStage::Encoded {
                options,
                arguments,
                token,
                ..
            } => {
                retire_selected_spawn_encoded_token(token);
                retire_selected_dist_encoded(options);
                retire_selected_dist_encoded(arguments);
            }
            SelectedDistSpawnStage::FrameSource {
                request, retained, ..
            } => {
                drop(request);
                retained.retire();
            }
            SelectedDistSpawnStage::Prepared {
                frame, retained, ..
            } => {
                drop(frame);
                retained.retire();
            }
            SelectedDistSpawnStage::Installed { .. } => {}
        }
    }
}

impl SelectedDistSpawnReplyHead {
    fn new(mut entry: PendingDistSpawnReply) -> Self {
        let mut token_generation = None;
        let token = entry.trace_token.take().and_then(|token| {
            if !token.is_current() {
                retire_selected_owned(token.into_wire_parts(entry.to.clone()).0);
                return None;
            }
            token_generation = token.event_generation();
            let (label, flags, serial, sender, last_count) =
                token.into_wire_parts(entry.to.clone());
            Some(SelectedSeqTokenParts {
                label,
                flags,
                serial,
                sender,
                last_count,
            })
        });
        Self {
            stage: Some(SelectedDistSpawnReplyStage::Source(entry)),
            token,
            token_generation,
        }
    }

    fn drive(
        mut self,
        node: &mut DreamNode,
        scheduler: &mut Scheduler,
    ) -> SelectedDistSpawnReplyDrive {
        let stage = self
            .stage
            .take()
            .expect("one selected spawn reply retains one FIFO stage");
        let next = match stage {
            SelectedDistSpawnReplyStage::Source(entry) => {
                let flags = SpawnReplyFlags {
                    link_setup: entry.link_setup,
                    monitor_setup: entry.monitor_setup,
                    reserved: 0,
                };
                let result = entry.result.as_ref().map_or_else(
                    || SpawnResult::Error(entry.error_reason.clone()),
                    |child| SpawnResult::Spawned(child.to_erly()),
                );
                let reply = PreparedDistSpawnReply::new(
                    entry.request_id.to_erly(),
                    entry.to.to_erly(),
                    flags,
                    result,
                );
                if self.token.is_some() {
                    let budget = match node
                        .selected_dist_spawn_reply_term_budget(&entry.peer_node, &reply)
                    {
                        Ok(budget) => budget,
                        Err(error) => {
                            tracing::trace!(target: "dreamvm_distribution::dist_spawn_reply", ?error,
                                "selected spawn reply token allowance refused");
                            publish_selected_spawn_reply_lost(entry, scheduler);
                            return SelectedDistSpawnReplyDrive::Complete;
                        }
                    };
                    let token = self.token.take().expect("original reply token");
                    match selected_dist_token_envelope(token) {
                        Ok(token) => {
                            let Some(label_budget) = token
                                .prefix
                                .len()
                                .checked_add(token.suffix.len())
                                .and_then(|len| budget.checked_sub(len))
                            else {
                                retire_selected_owned(token.label);
                                publish_selected_spawn_reply_lost(entry, scheduler);
                                return SelectedDistSpawnReplyDrive::Complete;
                            };
                            SelectedDistSpawnReplyStage::EncodingToken {
                                entry,
                                reply,
                                prefix: token.prefix,
                                suffix: token.suffix,
                                session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                                    token.label,
                                    label_budget,
                                ),
                            }
                        }
                        Err(token) => {
                            self.token = Some(token);
                            SelectedDistSpawnReplyStage::Source(entry)
                        }
                    }
                } else {
                    SelectedDistSpawnReplyStage::FrameSource {
                        entry,
                        reply,
                        retained: SelectedDistSpawnReplyRetainedSources::empty(),
                    }
                }
            }
            SelectedDistSpawnReplyStage::EncodingToken {
                entry,
                reply,
                prefix,
                suffix,
                session,
            } => match session.resume(SELECTED_DIST_ETF_WORK_BUDGET) {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    SelectedDistSpawnReplyStage::EncodingToken {
                        entry,
                        reply,
                        prefix,
                        suffix,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    mut session,
                    required,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    if session.reserve_work_capacity(required).is_err() {
                        retire_selected_owned(session.into_source());
                        publish_selected_spawn_reply_lost(entry, scheduler);
                        return SelectedDistSpawnReplyDrive::Complete;
                    }
                    SelectedDistSpawnReplyStage::EncodingToken {
                        entry,
                        reply,
                        prefix,
                        suffix,
                        session,
                    }
                }
                SelectedOwnedEtfEncodeProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    let (source, chunks, saves) = encoded.into_parts();
                    let token = match PreencodedEtfTerm::try_from_wrapped_segments(
                        prefix, chunks, suffix,
                    ) {
                        Ok(token) => token,
                        Err(error) => {
                            drop(error);
                            drop(saves);
                            retire_selected_owned(source);
                            publish_selected_spawn_reply_lost(entry, scheduler);
                            return SelectedDistSpawnReplyDrive::Complete;
                        }
                    };
                    SelectedDistSpawnReplyStage::FrameSource {
                        entry,
                        reply: reply.with_trace_token(token),
                        retained: SelectedDistSpawnReplyRetainedSources {
                            token_label: Some(source),
                            token_saves: saves.into_iter(),
                            retirement_incident: false,
                        },
                    }
                }
                SelectedOwnedEtfEncodeProgress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    debug_assert!(work_charged <= SELECTED_DIST_ETF_WORK_BUDGET);
                    tracing::trace!(target: "dreamvm_distribution::dist_spawn_reply", %error,
                            "selected spawn reply token encoding refused");
                    retire_selected_owned(source);
                    publish_selected_spawn_reply_lost(entry, scheduler);
                    return SelectedDistSpawnReplyDrive::Complete;
                }
            },
            SelectedDistSpawnReplyStage::FrameSource {
                entry,
                reply,
                retained,
            } => match node.prepare_selected_dist_spawn_reply(&entry.peer_node, reply) {
                Ok(frame) => SelectedDistSpawnReplyStage::Prepared {
                    entry,
                    frame,
                    retained,
                },
                Err(crate::node::SelectedNodePreparedSpawnReplyFailure::NoConnection {
                    reply,
                    ..
                }) => {
                    drop(reply);
                    retained.retire();
                    publish_selected_spawn_reply_lost(entry, scheduler);
                    return SelectedDistSpawnReplyDrive::Complete;
                }
                Err(crate::node::SelectedNodePreparedSpawnReplyFailure::Frame(error)) => {
                    let (kind, reply) = error.into_parts();
                    if kind == PreparedDistSpawnReplyFailureKind::Allocation {
                        SelectedDistSpawnReplyStage::FrameSource {
                            entry,
                            reply,
                            retained,
                        }
                    } else {
                        drop(reply);
                        retained.retire();
                        publish_selected_spawn_reply_lost(entry, scheduler);
                        return SelectedDistSpawnReplyDrive::Complete;
                    }
                }
            },
            SelectedDistSpawnReplyStage::Prepared {
                entry,
                frame,
                mut retained,
            } => {
                let requester = entry.to.to_erly();
                let request_ref = entry.request_id.to_erly();
                let commit = node.commit_selected_dist_spawn_reply(
                    &entry.peer_node,
                    frame,
                    entry.result.as_ref(),
                    &requester,
                    &request_ref,
                    entry.link_setup,
                    entry.monitor_setup,
                    || {
                        if self
                            .token_generation
                            .as_ref()
                            .is_some_and(|stamp| !stamp.is_current())
                        {
                            return Err(SelectedDistPublicationFailure::More);
                        }
                        retained.publish_one_magic_reference()?;
                        if self
                            .token_generation
                            .as_ref()
                            .is_some_and(|stamp| !stamp.is_current())
                        {
                            return Err(SelectedDistPublicationFailure::More);
                        }
                        Ok(())
                    },
                );
                match commit {
                    Ok(()) => {
                        retained.retire();
                        SelectedDistSpawnReplyStage::Installed { peer: entry.peer_node }
                    }
                    Err(crate::node::SelectedNodePreparedSpawnReplyCommitFailure::NoConnection { frame, .. }) => {
                        drop(frame); retained.retire();
                        publish_selected_spawn_reply_lost(entry, scheduler);
                        return SelectedDistSpawnReplyDrive::Complete;
                    }
                    Err(crate::node::SelectedNodePreparedSpawnReplyCommitFailure::Peer(
                        dreamvm_distribution::SelectedPreparedSpawnReplyCommitFailure::RelationshipStorage { frame },
                    )) => SelectedDistSpawnReplyStage::Prepared { entry, frame, retained },
                    Err(crate::node::SelectedNodePreparedSpawnReplyCommitFailure::Peer(
                        dreamvm_distribution::SelectedPreparedSpawnReplyCommitFailure::Send(failure),
                    )) => {
                        use dreamvm_distribution::SelectedPreparedSendCommitFailure as Failure;
                        match failure {
                            Failure::BackpressureStorage { frame } => SelectedDistSpawnReplyStage::Prepared { entry, frame, retained },
                            Failure::Precommit(PreparedFrameCommitFailure::Admission(error)) => {
                                let (kind, frame) = error.into_parts();
                                if matches!(kind, PreparedFrameAdmissionFailureKind::QueueBusy { .. }) {
                                    SelectedDistSpawnReplyStage::Prepared { entry, frame, retained }
                                } else {
                                    drop(frame); retained.retire();
                                    publish_selected_spawn_reply_lost(entry, scheduler);
                                    return SelectedDistSpawnReplyDrive::Complete;
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::More, mut frame,
                            }) => {
                                if self.token_generation.as_ref().is_some_and(|stamp| !stamp.is_current()) {
                                    retained.discard_obsolete_token(frame.take_trace_token_before_write());
                                    self.token_generation = None;
                                }
                                SelectedDistSpawnReplyStage::Prepared { entry, frame, retained }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::Terminal { incident }, frame,
                            }) => {
                                drop(frame); retained.retirement_incident |= incident; retained.retire();
                                publish_selected_spawn_reply_lost(entry, scheduler);
                                return SelectedDistSpawnReplyDrive::Complete;
                            }
                            Failure::Routability { frame, .. } => {
                                drop(frame); retained.retire();
                                publish_selected_spawn_reply_lost(entry, scheduler);
                                return SelectedDistSpawnReplyDrive::Complete;
                            }
                            Failure::Installed(error) => {
                                let inbox = scheduler.dist_inbox_sender();
                                quarantine_uncertain_connection(node, &entry.peer_node, &inbox);
                                tracing::trace!(target: "dreamvm_distribution::dist_spawn_reply", %error,
                                    "selected spawn reply installed before transport failure; peer retired");
                                retained.retire();
                                return SelectedDistSpawnReplyDrive::Complete;
                            }
                        }
                    }
                }
            }
            SelectedDistSpawnReplyStage::Installed { peer } => {
                if node.selected_dist_send_installed_pending(&peer) {
                    SelectedDistSpawnReplyStage::Installed { peer }
                } else {
                    return SelectedDistSpawnReplyDrive::Complete;
                }
            }
        };
        self.stage = Some(next);
        SelectedDistSpawnReplyDrive::Pending(self)
    }
}

impl Drop for SelectedDistSpawnReplyHead {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            retire_selected_owned(token.label);
        }
        if let Some(stage) = self.stage.take() {
            match stage {
                SelectedDistSpawnReplyStage::Source(entry) => drop(entry),
                SelectedDistSpawnReplyStage::EncodingToken { session, .. } => {
                    retire_selected_owned(session.into_source());
                }
                SelectedDistSpawnReplyStage::FrameSource {
                    reply, retained, ..
                } => {
                    drop(reply);
                    retained.retire();
                }
                SelectedDistSpawnReplyStage::Prepared {
                    frame, retained, ..
                } => {
                    drop(frame);
                    retained.retire();
                }
                SelectedDistSpawnReplyStage::Installed { .. } => {}
            }
        }
    }
}

impl SelectedDistSpawnReplyRetainedSources {
    fn empty() -> Self {
        Self {
            token_label: None,
            token_saves: Vec::new().into_iter(),
            retirement_incident: false,
        }
    }
    fn publish_one_magic_reference(&mut self) -> Result<(), SelectedDistPublicationFailure> {
        match publish_one_deferred(
            &mut [&mut self.token_saves],
            DeferredMagicReferenceSave::publish,
        ) {
            DeferredPublicationStep::Complete => Ok(()),
            DeferredPublicationStep::More => Err(SelectedDistPublicationFailure::More),
            DeferredPublicationStep::Rejected(_) => {
                Err(SelectedDistPublicationFailure::Terminal { incident: false })
            }
            DeferredPublicationStep::Panicked => {
                Err(SelectedDistPublicationFailure::Terminal { incident: true })
            }
        }
    }
    fn discard_obsolete_token(&mut self, token: Option<PreencodedEtfTerm>) {
        drop((token, std::mem::take(&mut self.token_saves)));
        self.retirement_incident |= self.token_label.take().is_some_and(retire_selected_owned);
    }
    fn retire(self) {
        let Self {
            token_label,
            token_saves,
            retirement_incident,
        } = self;
        drop(token_saves);
        if token_label.is_some_and(retire_selected_owned) || retirement_incident {
            tracing::error!(target: "dreamvm_distribution::dist_spawn_reply",
                "contained spawn reply source retirement incident");
        }
    }
}

fn publish_selected_spawn_reply_lost(entry: PendingDistSpawnReply, scheduler: &mut Scheduler) {
    let PendingDistSpawnReply {
        peer_node: _,
        to,
        request_id,
        result,
        error_reason,
        link_setup,
        monitor_setup,
        trace_token,
    } = entry;
    drop(error_reason);
    if trace_token.is_some_and(|token| retire_selected_owned(token.into_wire_parts(to.clone()).0)) {
        tracing::error!(target: "dreamvm_distribution::dist_spawn_reply",
            "contained selected spawn reply label retirement incident");
    }
    let Some(child) = result else {
        return;
    };
    scheduler
        .dist_inbox_sender()
        .push(DistEvent::SpawnRequestReplyLost {
            child,
            remote_parent: to,
            request_id,
            link: link_setup,
            monitor: monitor_setup,
        });
    scheduler.dist_inbox_notify().notify_one();
}

// A pending pass returns the withdrawn FIFO head inline, so restoring it
// cannot fail allocation after publication preparation.
#[allow(clippy::large_enum_variant)]
enum SelectedDistSpawnReplyDrive {
    Pending(SelectedDistSpawnReplyHead),
    Complete,
}

// Preserve the exact withdrawn spawn head without allocating on retry.
#[allow(clippy::large_enum_variant)]
enum SelectedDistSpawnDrive {
    Pending(SelectedDistSpawnHead),
    Complete,
}

// Preserve the exact withdrawn send head without allocating on retry.
#[allow(clippy::large_enum_variant)]
enum SelectedDistHeadDrive {
    Pending(SelectedDistSendHead),
    Complete,
}

#[derive(Clone, Copy)]
enum SelectedDistPublicationFailure {
    More,
    Terminal { incident: bool },
}

impl SelectedDistRetainedSources {
    fn discard_obsolete_token(&mut self, token: Option<PreencodedEtfTerm>) {
        // Retain the label owner while its encoded segments and unconsumed
        // hooks retire, then contain the final original graph retirement.
        drop((token, std::mem::take(&mut self.token_saves)));
        self.retirement_incident |= self.token_label.take().is_some_and(retire_selected_owned);
    }

    fn publish_one_magic_reference(&mut self) -> Result<(), SelectedDistPublicationFailure> {
        match publish_one_deferred(
            &mut [&mut self.message_saves, &mut self.token_saves],
            DeferredMagicReferenceSave::publish,
        ) {
            DeferredPublicationStep::Complete => Ok(()),
            DeferredPublicationStep::More => Err(SelectedDistPublicationFailure::More),
            DeferredPublicationStep::Rejected(_) => {
                Err(SelectedDistPublicationFailure::Terminal { incident: false })
            }
            DeferredPublicationStep::Panicked => {
                Err(SelectedDistPublicationFailure::Terminal { incident: true })
            }
        }
    }

    fn retire(self) {
        let message_incident = retire_selected_owned(self.message);
        let token_incident = self.token_label.is_some_and(retire_selected_owned);
        if self.retirement_incident || message_incident || token_incident {
            tracing::error!(
                target: "dreamvm_distribution::dist_send",
                "contained selected distribution source retirement incident",
            );
        }
    }
}

impl SelectedDistSpawnRetainedSources {
    fn discard_obsolete_token(&mut self, token: Option<PreencodedEtfTerm>) {
        drop((token, std::mem::take(&mut self.token_saves)));
        self.retirement_incident |= self.token_label.take().is_some_and(retire_selected_owned);
    }

    fn publish_one_magic_reference(&mut self) -> Result<(), SelectedDistPublicationFailure> {
        let step = publish_one_deferred(
            &mut [
                &mut self.option_saves,
                &mut self.token_saves,
                &mut self.argument_saves,
            ],
            DeferredMagicReferenceSave::publish,
        );
        match step {
            DeferredPublicationStep::Complete => Ok(()),
            DeferredPublicationStep::More => Err(SelectedDistPublicationFailure::More),
            DeferredPublicationStep::Rejected(_) => {
                Err(SelectedDistPublicationFailure::Terminal { incident: false })
            }
            DeferredPublicationStep::Panicked => {
                Err(SelectedDistPublicationFailure::Terminal { incident: true })
            }
        }
    }

    fn retire(self) {
        let option_incident = retire_selected_owned(self.options);
        let argument_incident = retire_selected_owned(self.arguments);
        let token_incident = self.token_label.is_some_and(retire_selected_owned);
        if self.retirement_incident || option_incident || argument_incident || token_incident {
            tracing::error!(
                target: "dreamvm_distribution::dist_spawn_request",
                "contained selected distribution spawn source retirement incident",
            );
        }
    }
}

fn retire_selected_spawn_encoded_token(token: Option<SelectedEncodedSeqToken>) {
    if let Some(token) = token {
        retire_selected_dist_encoded(token.label);
    }
}

fn retire_selected_owned(source: OwnedTerm) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))).is_err()
}

fn retire_selected_dist_encoded(source: SelectedEncodedOwnedSource) {
    let SelectedEncodedOwnedSource {
        source,
        chunks,
        saves,
    } = source;
    let incident = retire_selected_owned(source);
    drop((chunks, saves));
    if incident {
        tracing::error!(
            target: "dreamvm_distribution::dist_send",
            "contained selected distribution encoded-source retirement incident",
        );
    }
}

fn retire_selected_dist_initial(message: OwnedTerm, token: Option<SelectedSeqTokenParts>) {
    let message_incident = retire_selected_owned(message);
    let token_incident = token
        .map(|token| retire_selected_owned(token.label))
        .unwrap_or(false);
    if message_incident || token_incident {
        tracing::error!(
            target: "dreamvm_distribution::dist_send",
            "contained selected distribution initial-source retirement incident",
        );
    }
}

fn retire_selected_dist_spawn_initial(options: OwnedTerm, arguments: OwnedTerm) {
    let option_incident = retire_selected_owned(options);
    let argument_incident = retire_selected_owned(arguments);
    if option_incident || argument_incident {
        tracing::error!(
            target: "dreamvm_distribution::dist_spawn_request",
            "contained selected distribution spawn retirement incident",
        );
    }
}

fn retire_selected_dist_spawn_request(request: PendingDistSpawnRequest) {
    let PendingDistSpawnRequest {
        connection_epoch,
        target_node,
        from,
        group_leader,
        module,
        function,
        arity,
        args,
        request_ref,
        options,
        trace_token,
    } = request;
    if let Some(token) = trace_token {
        let (label, ..) = token.into_wire_parts(from.clone());
        if retire_selected_owned(label) {
            tracing::error!(target: "dreamvm_distribution::dist_spawn_request", "contained unclaimed spawn token retirement panic");
        }
    }
    retire_selected_dist_spawn_initial(options, args);
    drop((
        connection_epoch,
        target_node,
        from,
        group_leader,
        module,
        function,
        arity,
        request_ref,
    ));
}

fn retire_selected_dist_envelope(message: OwnedTerm, token: Option<SelectedSeqTokenEnvelope>) {
    let message_incident = retire_selected_owned(message);
    let token_incident = token
        .map(|token| retire_selected_owned(token.label))
        .unwrap_or(false);
    if message_incident || token_incident {
        tracing::error!(
            target: "dreamvm_distribution::dist_send",
            "contained selected distribution envelope retirement incident",
        );
    }
}

fn selected_dist_wire_target(
    target: &dreamvm_process::DistSendTarget,
) -> Option<(NodeName, PreparedDistSendTarget)> {
    match target {
        dreamvm_process::DistSendTarget::Pid { pid, priority } => Some((
            NodeName::from_atom(pid.node_atom()).ok()?,
            PreparedDistSendTarget::Pid {
                pid: pid.to_erly(),
                priority: *priority,
            },
        )),
        dreamvm_process::DistSendTarget::AliasRef { alias, priority } => Some((
            NodeName::from_atom(alias.node_atom()).ok()?,
            PreparedDistSendTarget::Alias {
                alias: alias.to_erly(),
                priority: *priority,
            },
        )),
        dreamvm_process::DistSendTarget::RegName {
            name,
            node,
            priority,
        } => Some((
            NodeName::from_atom(node.atom().clone()).ok()?,
            PreparedDistSendTarget::RegName {
                name: name.atom().clone(),
                priority: *priority,
            },
        )),
    }
}

fn selected_dist_i64_wire_len(value: i64) -> usize {
    if (0..=255).contains(&value) {
        return 2;
    }
    if (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&value) {
        return 5;
    }
    3 + selected_dist_i64_digits(value)
}

fn selected_dist_i64_digits(value: i64) -> usize {
    let bytes = value.unsigned_abs().to_le_bytes();
    bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map(|index| index + 1)
        .unwrap_or(1)
}

fn write_selected_dist_i64(value: i64, out: &mut Vec<u8>) {
    if let Ok(value) = u8::try_from(value) {
        out.extend_from_slice(&[97, value]);
        return;
    }
    if let Ok(value) = i32::try_from(value) {
        out.push(98);
        out.extend_from_slice(&value.to_be_bytes());
        return;
    }
    let digits = selected_dist_i64_digits(value);
    out.extend_from_slice(&[110, digits as u8, u8::from(value.is_negative())]);
    out.extend_from_slice(&value.unsigned_abs().to_le_bytes()[..digits]);
}

fn selected_dist_atom_wire_len(atom: &erly_symbols::Atom) -> Option<usize> {
    let bytes = atom.as_bytes();
    u16::try_from(bytes.len()).ok()?;
    Some(if bytes.len() <= u8::MAX as usize {
        2 + bytes.len()
    } else {
        3 + bytes.len()
    })
}

fn write_selected_dist_atom(atom: &erly_symbols::Atom, out: &mut Vec<u8>) -> Option<()> {
    let bytes = atom.as_bytes();
    if let Ok(len) = u8::try_from(bytes.len()) {
        out.extend_from_slice(&[119, len]);
    } else {
        let len = u16::try_from(bytes.len()).ok()?;
        out.push(118);
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(bytes);
    Some(())
}

fn selected_dist_pid_wire_len(pid: &erly_symbols::Pid) -> Option<usize> {
    selected_dist_atom_wire_len(pid.node())?.checked_add(13)
}

fn write_selected_dist_pid(pid: &erly_symbols::Pid, out: &mut Vec<u8>) -> Option<()> {
    out.push(88);
    write_selected_dist_atom(pid.node(), out)?;
    out.extend_from_slice(&pid.id().to_be_bytes());
    out.extend_from_slice(&pid.serial().to_be_bytes());
    out.extend_from_slice(&pid.creation().to_be_bytes());
    Some(())
}

fn selected_dist_token_envelope(
    token: SelectedSeqTokenParts,
) -> Result<SelectedSeqTokenEnvelope, SelectedSeqTokenParts> {
    let sender_len = match &token.sender {
        dreamvm_resources::SeqTraceSender::Pid(pid) => selected_dist_pid_wire_len(&pid.to_erly()),
        dreamvm_resources::SeqTraceSender::Node(node) => selected_dist_atom_wire_len(node),
    };
    let Some(prefix_len) = 2usize.checked_add(selected_dist_i64_wire_len(token.flags)) else {
        return Err(token);
    };
    let Some(suffix_len) = selected_dist_i64_wire_len(token.serial)
        .checked_add(sender_len.unwrap_or(usize::MAX))
        .and_then(|len| len.checked_add(selected_dist_i64_wire_len(token.last_count)))
    else {
        return Err(token);
    };
    let mut prefix = Vec::new();
    let mut suffix = Vec::new();
    if prefix.try_reserve_exact(prefix_len).is_err()
        || suffix.try_reserve_exact(suffix_len).is_err()
    {
        return Err(token);
    }
    prefix.extend_from_slice(&[104, 5]);
    write_selected_dist_i64(token.flags, &mut prefix);
    write_selected_dist_i64(token.serial, &mut suffix);
    let written = match &token.sender {
        dreamvm_resources::SeqTraceSender::Pid(pid) => {
            write_selected_dist_pid(&pid.to_erly(), &mut suffix)
        }
        dreamvm_resources::SeqTraceSender::Node(node) => {
            write_selected_dist_atom(node, &mut suffix)
        }
    };
    if written.is_none() {
        return Err(token);
    }
    write_selected_dist_i64(token.last_count, &mut suffix);
    debug_assert_eq!(prefix.len(), prefix_len);
    debug_assert_eq!(suffix.len(), suffix_len);
    Ok(SelectedSeqTokenEnvelope {
        label: token.label,
        prefix: prefix.into_boxed_slice(),
        suffix: suffix.into_boxed_slice(),
    })
}

/// Scheduler-independent form of distributed-spawn link reconciliation.
///
/// The process-layer intent keeps an exit reason as a process-owned `Term` so
/// the primary scheduler can collect it normally. A worker must detach that
/// reason before handing the intent to the distribution coordinator.
pub(crate) struct DetachedDistSpawnLink {
    connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
    peer_node: NodeName,
    requester: DreamPid,
    child: DreamPid,
    outcome: DetachedDistSpawnLinkOutcome,
}

pub(crate) enum DetachedDistSpawnLinkOutcome {
    /// Reconcile the successful remote child with the requester's local link.
    Bind,
    /// Tear down the remote relationship with this detached exit reason.
    Exit(dreamvm_term::OwnedTerm),
}

/// One scheduler-independent outbound operation from a sibling worker.
///
/// A worker publishes its whole claimed outbox as one operation, already merged
/// into the order its processes produced the signals, so the coordinator
/// replays it onto the wire in that order. Scheduler-local monitor setup
/// failures use the same FIFO so their wire replies are not stranded on a
/// sibling worker.
pub(crate) enum WorkerDistOp {
    Outbox(DetachedDistOutboxClaim),
}

/// Claim a scheduler's outbox for the coordinator, its send and spawn-link
/// payloads detached so the claim can leave the thread.
///
/// Nothing is filtered by liveness. A process that died after queueing a link
/// or monitor setup still sent it in OTP, and its exit queued the link-death
/// EXIT or DEMONITOR right behind it in the same production order, so the peer
/// ends with no stale state. Filtering here would also drop the setup of a
/// process that merely moved to another scheduler.
pub(crate) fn claim_detached_outbox(scheduler: &mut Scheduler) -> DetachedDistOutboxClaim {
    scheduler
        .dist_outbox()
        .claim()
        .map_payloads(detach_owned_dist_send, detach_dist_spawn_link)
}

/// Retire a terminal worker batch without encoding, dialing or admitting terms.
/// Its sends move into the same original ingress so refused receipts retain the
/// suffix.
pub(crate) fn retire_terminal_worker_op(node: &mut DreamNode, op: WorkerDistOp) {
    let WorkerDistOp::Outbox(claim) = op;
    node.install_outbound_claim(claim);
}

/// Retire the primary's original outbox after the worker FIFO prefix.
pub(crate) fn retire_terminal_primary_outbox(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
) -> bool {
    if !node.retire_selected_dist_terminal(scheduler) {
        return false;
    }
    node.install_outbound_claim(claim_detached_outbox(scheduler));
    node.retire_selected_dist_terminal(scheduler)
}

fn retire_terminal_source<T>(source: T) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))).is_err() {
        tracing::error!(target: "dreamvm_distribution::terminal", "contained terminal distribution source retirement incident");
    }
}

fn retire_terminal_exit(reason: OwnedTerm, token: Option<dreamvm_process::OwnedSeqTraceToken>) {
    retire_selected_owned(reason);
    if let Some(token) = token {
        let (label, _, _, _, _) = token.into_receive_event_parts();
        retire_selected_owned(label);
    }
}

fn retire_terminal_link_exit(entry: PendingDistLinkExit) {
    retire_terminal_exit(entry.reason, entry.trace_token);
}

pub(crate) fn detach_dist_spawn_link(entry: PendingDistSpawnLink) -> DetachedDistSpawnLink {
    DetachedDistSpawnLink {
        connection_epoch: entry.connection_epoch,
        peer_node: entry.peer_node,
        requester: entry.requester,
        child: entry.child,
        outcome: match entry.outcome {
            dreamvm_process::DistSpawnLinkOutcome::Bind => DetachedDistSpawnLinkOutcome::Bind,
            dreamvm_process::DistSpawnLinkOutcome::Exit(reason) => {
                DetachedDistSpawnLinkOutcome::Exit(reason)
            }
        },
    }
}

pub(crate) fn detach_owned_dist_send(
    send: dreamvm_process::PendingOwnedDistSend,
) -> DetachedOwnedDistSend {
    let off_vm_call_ref = send.off_vm_call_ref().cloned();
    let native_fiber_receipt = send
        .native_fiber_send_receipt()
        .map(|(receipt, generation)| (receipt.clone(), generation));
    let original_connection_id = send.original_connection_id();
    let (target, from, payload) = send.into_parts();
    DetachedOwnedDistSend {
        target,
        from,
        original_connection_id,
        payload,
        off_vm_call_ref,
        native_fiber_receipt,
    }
}

/// Tear down peers whose next abandoned distributed-spawn relationship could
/// not fit in the VM cleanup registry.
pub(crate) fn quarantine_dist_spawn_cleanup_overflows(node: &mut DreamNode, scheduler: &Scheduler) {
    let inbox = scheduler.dist_inbox_sender();
    // Claim edge-triggered notifications, then enforce the level-triggered
    // quarantine. The latter matters when the remote side reconnects inbound
    // before every scheduler home has applied the old connection's node-down.
    let _ = scheduler.take_dist_spawn_cleanup_quarantines();
    for (peer, _) in scheduler.dist_spawn_cleanup_quarantined_peers() {
        if node.selected_dist_spawn_connection_epoch(&peer).is_none() {
            continue;
        }
        tracing::warn!(
            peer = %peer,
            "distributed-spawn cleanup budget exhausted; quarantining peer connection"
        );
        quarantine_uncertain_connection(node, &peer, &inbox);
    }
}

impl DreamNode {
    /// Drive one scheduler-facing distribution cycle.
    ///
    /// This drains BEAM-triggered connects and outbound signals in production order,
    /// reconciles distribution backpressure, polls every peer into the
    /// scheduler inbox, applies requested disconnects and node flags, and
    /// refreshes the BIF-visible peer snapshot.
    ///
    /// The surrounding runtime still owns scheduler reduction batches,
    /// [`crate::InboundListenerTask`] drive calls, reconnect timing, and
    /// shutdown ordering.
    ///
    /// # Quiet-peer wait
    ///
    /// Immediately before polling, a runnable process or pollable trap selects
    /// a short read window because the runtime will return for another cycle.
    /// An idle scheduler keeps the full peer-poll window, capped by its nearest
    /// timer deadline so earlier drive work cannot make `receive ... after`
    /// late. Transport ticks and dead-peer handling run before the bounded read
    /// for every window.
    ///
    /// # Errors
    ///
    /// Returns a receive-side polling error after publishing any node state
    /// already observed during this cycle. Individual outbound peer failures
    /// retain their BEAM semantics and do not fail the whole node.
    ///
    /// # Cancellation
    ///
    /// This operation is not cancellation-safe. It takes ownership of queued
    /// scheduler work before awaiting transport operations. A runtime must let
    /// each started drive cycle finish.
    pub async fn drive_scheduler_once(
        &mut self,
        scheduler: &mut Scheduler,
    ) -> Result<usize, NodeCoordError> {
        self.drive_scheduler_once_with_read_policy(scheduler, PeerReadPolicy::Adaptive)
            .await
    }

    /// Drive one scheduler-facing distribution cycle without waiting on a
    /// quiet peer read.
    ///
    /// This is the boot-loop counterpart of [`Self::drive_scheduler_once`]. A
    /// boot executor invokes it before every bounded scheduler slot, so waiting
    /// for the ordinary 50 ms read window here would multiply startup latency.
    /// The transport still performs its tick and dead-peer checks before its
    /// zero-duration read.
    ///
    /// # Errors
    ///
    /// Same condition as [`Self::drive_scheduler_once`]: returns a receive-side
    /// polling error after publishing any node state already observed during
    /// this cycle. Individual outbound peer failures retain their BEAM
    /// semantics and do not fail the whole node.
    ///
    /// # Cancellation
    ///
    /// Not cancellation-safe, for the same reason as
    /// [`Self::drive_scheduler_once`]: it takes ownership of queued scheduler
    /// work before awaiting transport operations. A runtime must let each
    /// started drive cycle finish.
    pub async fn drive_scheduler_boot_once(
        &mut self,
        scheduler: &mut Scheduler,
    ) -> Result<usize, NodeCoordError> {
        self.drive_scheduler_once_with_read_policy(
            scheduler,
            PeerReadPolicy::Fixed(std::time::Duration::ZERO),
        )
        .await
    }

    async fn drive_scheduler_once_with_read_policy(
        &mut self,
        scheduler: &mut Scheduler,
        read_policy: PeerReadPolicy,
    ) -> Result<usize, NodeCoordError> {
        let context = self.allocation_context().cloned();
        crate::listener::AccountedNodeFuture::new(
            self.drive_scheduler_once_with_read_policy_inner(scheduler, read_policy),
            context,
        )
        .await
    }

    async fn drive_scheduler_once_with_read_policy_inner(
        &mut self,
        scheduler: &mut Scheduler,
        read_policy: PeerReadPolicy,
    ) -> Result<usize, NodeCoordError> {
        quarantine_dist_spawn_cleanup_overflows(self, scheduler);
        let inbox = scheduler.dist_inbox_sender();
        let net_ticktime_state = scheduler.net_ticktime_state();
        for request in net_ticktime_state.drain() {
            let reply = self.begin_net_ticktime_change(
                request.milliseconds,
                request.transition_period_ms,
                &net_ticktime_state,
            );
            let _ = request.reply.send(reply);
        }
        self.advance_net_ticktime_change(&net_ticktime_state, &inbox)?;

        // Inbound name monitors carry no wire frame, so they stay out of the
        // production-ordered ingress. Binding them first is never later than
        // the local-exit fan-out that reads them.
        flush_pending_dist_name_monitor_binds(self, scheduler);

        if self.outbound_ingress_is_empty() {
            self.claim_next_outbox_batch(scheduler).await;
        }

        self.advance_outbound_controls(scheduler).await;
        if self.has_active_dist_head() {
            self.drive_selected_dist_head_once(scheduler).await;
            self.advance_outbound_controls(scheduler).await;
            if self.outbound_ingress_is_empty() {
                self.claim_next_outbox_batch(scheduler).await;
                self.advance_outbound_controls(scheduler).await;
            }
        }

        self.drain_busy_dist_suspends(&inbox);
        self.backstop_flush_dist();
        self.drain_busy_dist_resumes(&inbox);
        // Resolve adaptive timing only after every connection drain and
        // awaited outbound operation. Sampling at drive entry lets that work
        // consume a receive deadline before the quiet-peer read even starts.
        let read_window = read_policy.resolve(scheduler, self.selected_dist_outbound_pending());
        let poll_result = self.poll_all_with_read_window(&inbox, read_window).await;

        for peer_name in
            dreamvm_bif_erlang::lifecycle::drain_disconnect_requests_on(&scheduler.vm_registries())
        {
            if let Ok(peer_name) = NodeName::parse(&peer_name)
                && let Err(error) = self.disconnect_and_fanout(&peer_name, &inbox).await
            {
                tracing::warn!(
                    peer = %peer_name,
                    %error,
                    "dist: requested disconnect retains teardown for admission retry",
                );
            }
        }

        for change in
            dreamvm_bif_erlang::lifecycle::drain_node_flag_changes_on(&scheduler.vm_registries())
        {
            match change {
                dreamvm_bif_erlang::NodeFlagChange::Hidden(hidden) => {
                    self.with_visibility_mut(!hidden);
                }
                dreamvm_bif_erlang::NodeFlagChange::Listen(false) => {
                    self.stop_listening();
                }
                dreamvm_bif_erlang::NodeFlagChange::Listen(true) => {
                    self.resume_listening().await;
                }
            }
        }

        poll_result
    }
}

async fn pump_scheduler_until<F>(scheduler: &mut Scheduler, fut: F) -> F::Output
where
    F: Future,
{
    tokio::pin!(fut);
    loop {
        let drained = tokio::task::block_in_place(|| {
            for _ in 0..256 {
                match scheduler.run_one() {
                    RunResult::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                        return true;
                    }

                    RunResult::ResidentActionWait(_)
                    | RunResult::ProfileDeliveryWait
                    | RunResult::TraceLifecycleWait => {
                        scheduler.park_for_io_public(10);
                        return true;
                    }
                    RunResult::Drained => return true,
                    _ => {}
                }
            }
            false
        });
        if drained {
            // No runnable BEAM work. Whatever `fut` waits on is off-VM, so
            // parking is right: re-running an empty scheduler would spin.
            tokio::select! {
                biased;
                output = &mut fut => return output,
                _ = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        } else {
            // The batch ran out before the scheduler did, so there is more
            // BEAM work queued. On the `epmd_module` dial path that work is
            // what produces the callback reply `fut` awaits. Sleeping
            // here would quantise the dial to 256 reductions per millisecond.
            // Yield instead: the reactor gets its turn, then the next batch
            // runs immediately.
            tokio::select! {
                biased;
                output = &mut fut => return output,
                () = tokio::task::yield_now() => {}
            }
        }
    }
}

pub(crate) async fn maybe_pump_dial<F: Future>(
    pump: bool,
    scheduler: &mut Scheduler,
    fut: F,
) -> F::Output {
    if pump {
        pump_scheduler_until(scheduler, fut).await
    } else {
        fut.await
    }
}

pub(crate) async fn drain_beam_connect_requests(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let connect_state = scheduler.connect_state();
    for mut req in dreamvm_bif_erlang::lifecycle::drain_connect_requests_on(&connect_state) {
        let peer_node = req.node.clone();
        let connected = if peer_node == *node.local_name() {
            // A connect to this node's own name is a no-op success. OTP's
            // `net_kernel:handle_call({connect, _, Node}, ...)` returns `true`
            // when `Node =:= node()` before connection setup. Keep that rule at
            // the shared driver boundary as well as the BIF front door because
            // the native net_kernel host also produces connect requests.
            // Reaching `DreamNode::connect` here would dial the incumbent
            // listener, install the node as its own peer, and turn the later
            // teardown into a spurious local `noconnection`.
            true
        } else if scheduler.dist_spawn_cleanup_peer_quarantined(&peer_node) {
            false
        } else if node.is_connected(&peer_node) {
            true
        } else if req.reply.is_none() && scheduler.dist_auto_connect_is_never() {
            false
        } else {
            // Managed cookie selection and custom EPMD can both await BEAM
            // callbacks. This drain runs between scheduler batches, so drive
            // the original VM while the dial waits for those same owners.
            let pump = node.dial_requires_vm_progress();
            match maybe_pump_dial(pump, scheduler, node.connect(&peer_node)).await {
                Ok(()) => {
                    tracing::info!(peer = %peer_node, "BEAM-triggered distribution connection established");
                    true
                }
                Err(e) => {
                    tracing::debug!(
                        peer = %peer_node,
                        err = %e,
                        "BEAM-triggered distribution connect failed"
                    );
                    false
                }
            }
        };
        // Stop buffering `[noconnect]` sends to this node now the dial resolved.
        req.complete_pending();
        if !connected {
            // A failed dial is the one arm where `erlang:monitor_node(Node,
            // true)` owes an immediate `{nodedown, Node}`: OTP traps to
            // `dmonitor_node(Node, _, [])` when the auto-connect could not be
            // started, and that function's whole body is
            // `self() ! {nodedown, Node}` (`erlang.erl:12546`). A successful
            // dial leaves the watch armed for the real disconnect.

            scheduler
                .dist_inbox_sender()
                .push(DistEvent::MonitorNodeConnectFailed {
                    node: req.node.clone(),
                    primary: true,
                });
        }
        if let Some(reply) = req.reply {
            // Invoke the producer's reply callback with the `connect_node/1`
            // boolean. The BIF trap's callback forwards onto its `tokio::oneshot`
            // (a dropped receiver -- the trapped BIF gave up -- is ignored); the
            // native net_kernel host's callback replies the `'$gen_call'`.
            reply(connected);
        }
    }
}

/// Establish one off-VM channel monitor, then perform its optional action.
async fn flush_dist_off_vm_channel_monitor(
    node: &mut DreamNode,
    pending_monitor: PendingOffVmRemoteChannelMonitor,
    scheduler: &mut Scheduler,
) {
    if !scheduler.has_channel_alias(&pending_monitor.ref_) {
        return;
    }

    let Ok(target_node) = NodeName::from_atom(pending_monitor.target.node_atom()) else {
        scheduler
            .dist_outbox()
            .complete_channel_alias_server_down_owned(
                &pending_monitor.ref_,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("noconnection")),
            );
        return;
    };
    let monitor = node
        .send_channel_monitor_p_to_node(
            &target_node,
            &pending_monitor.wire_watcher,
            &pending_monitor.target,
            pending_monitor.ref_.clone(),
        )
        .await;
    if !matches!(monitor, Ok(true)) {
        if monitor.is_err() {
            let inbox = scheduler.dist_inbox_sender();
            quarantine_uncertain_connection(node, &target_node, &inbox);
        };

        scheduler
            .dist_outbox()
            .complete_channel_alias_server_down_owned(
                &pending_monitor.ref_,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("noconnection")),
            );
        return;
    }

    // Recheck after the await so a future concurrently pumped driver cannot
    // leave a remote monitor behind after caller cancellation. The current
    // single-owner driver cannot consume the alias during this await.
    if !scheduler.has_channel_alias(&pending_monitor.ref_) {
        let rollback = node
            .rollback_channel_monitor_p(&target_node, &pending_monitor.ref_)
            .await;
        if rollback.is_err() {
            let inbox = scheduler.dist_inbox_sender();
            quarantine_uncertain_connection(node, &target_node, &inbox);
        }
        return;
    }

    scheduler
        .dist_outbox()
        .establish_off_vm_channel_monitor(&pending_monitor);

    match pending_monitor.action {
        OffVmRemoteAction::MonitorOnly => {}
        OffVmRemoteAction::Call { payload, admission } => {
            scheduler
                .dist_outbox()
                .commit_off_vm_channel_call(admission, payload);
        }
    };
    // `Ok(false)` is benign: a same-batch monitor exit or physical
    // connection replacement may already have retired the old entry.
    // Only a write error leaves the peer's monitor state uncertain.
}

/// Retire the connection monitor after a reply or local cancellation consumes
/// the corresponding off-VM alias.
async fn flush_dist_off_vm_channel_demonitor(
    node: &mut DreamNode,
    entry: PendingOffVmRemoteChannelDemonitor,
    scheduler: &mut Scheduler,
) {
    // Absence is benign for the same reasons as request-send rollback: the
    // monitor can have been retired earlier in the ordered event batch.
    if node
        .rollback_channel_monitor_p(&entry.target_node, &entry.ref_)
        .await
        .is_err()
    {
        let inbox = scheduler.dist_inbox_sender();
        quarantine_uncertain_connection(node, &entry.target_node, &inbox);
    }
}

/// Request an outbound connection for every not-yet-connected node this
/// cycle's parked sends are addressed to -- BEAM's auto-connect-on-send.
///
/// In OTP a send is what BRINGS THE CONNECTION UP. `erl_send` (the `!`
/// operator and `erlang:send/2`) calls `do_send` with `connect = 1`
/// unconditionally, and `send_3` passes `1` unless the caller wrote
/// `[noconnect]` (`erts/emulator/beam/bif.c`). That flag reaches
/// `erts_dsig_prepare`, which on an `ERTS_DE_STATE_IDLE` dist entry calls
/// `erts_auto_connect` -- marking the entry PENDING and posting
/// `{auto_connect, Node, DHandle}` to `net_kernel` -- and then retries, so the
/// send lands on `ERTS_DSIG_PREP_PENDING` and is buffered onto the forming
/// connection rather than failing with `ERTS_DSIG_PREP_NOT_CONNECTED`
/// (`erts/emulator/beam/dist.c`).
///
/// DREAM's equivalent of that IDLE dist entry is a node absent from the peer
/// pool, and its equivalent of `erts_auto_connect` is a queued
/// [`ConnectReq`](dreamvm_bif_erlang::ConnectReq). Without this step a remote
/// send to a cold node was parked on `pending_dist_sends`, found no peer at
/// flush time, and was dropped with nothing having dialled -- so
/// `{Name, Node} ! Msg`, `gen_server:cast/2` and every `pg` / `global`
/// broadcast to a not-yet-meshed node silently went nowhere, while OTP
/// connected and delivered.
///
/// Running here rather than at send time is what makes the connection
/// same-cycle: [`drain_beam_connect_requests`] dials immediately below, and
/// [`flush_pending_dist_sends`] then finds the peer in the pool. It also makes
/// the trigger uniform across every producer of a remote send -- the `!`
/// operator, `erlang:send/2,3`, a native host's `HostOp::Send`, and an alias
/// reply all park on the same queue, so none of them needs its own hook.
///
/// `[noconnect]` is unaffected: `erlang:send/3` resolves that option in the BIF
/// and returns the atom `noconnect` without ever parking a send, so there is
/// nothing here to dial for. The one case it does park -- a `[noconnect]` send
/// riding an ALREADY-pending connection, is deduplicated by queue admission.
///
/// A dial that fails leaves the peer out of the pool, and the flush then drops
/// the message. That is BEAM's `!`-on-an-unreachable-node semantics: fire and
/// forget, never an error to the sender.
///
/// The request is queued against the scheduler's OWN connect state rather than
/// through `dreamvm_bif_erlang::lifecycle::enqueue_auto_connect`, which reads
/// the thread-local VM: this driver runs off-slot, so the thread-local would
/// name unrelated default state and the dial would never be drained. That is
/// the same explicit-state discipline as `drain_connect_requests_on`.
fn request_autoconnect_for_pending_dist_sends(node: &DreamNode, scheduler: &Scheduler) {
    use dreamvm_process::DistSendTarget;

    if scheduler.pending_dist_sends().is_empty() || scheduler.dist_auto_connect_is_never() {
        return;
    }
    let connect_state = scheduler.connect_state();
    for send in scheduler.pending_dist_sends() {
        if send.original_connection_id().is_some() {
            // An accepted connected send never becomes new connection demand.
            continue;
        }
        // Every target shape carries its node's canonical `erly_symbols::Atom`:
        // `AtomIndex` wraps that identity rather than replacing it (ADR 0004),
        // so the name is readable from the original target without an atom-table
        // lookup.
        let peer = match send.target() {
            DistSendTarget::Pid { pid, .. } => pid.node_atom(),
            DistSendTarget::AliasRef { alias, .. } => alias.node_atom(),
            DistSendTarget::RegName { node: node_idx, .. } => node_idx.atom().clone(),
        };
        // An unparseable node name cannot name a peer; the flush drops it too.
        let Ok(peer) = NodeName::from_atom(peer) else {
            continue;
        };
        // A send addressed to this node's own name is delivered locally, and an
        // already-pooled peer needs no dial.
        if peer == *node.local_name() || node.is_connected(&peer) {
            continue;
        }
        // Queue admission deduplicates work while the exact directory lease
        // keeps the node pending through the dial and its cancellation.
        if let Ok(admission) = connect_state.prepare_auto_connect(peer) {
            admission.commit();
        }
    }
}

const SELECTED_DIST_ETF_WORK_BUDGET: usize = 64;

/// Turns a send head may take in one drive call while each turn advances it.
const SELECTED_DIST_SEND_TURNS_PER_DRIVE: usize = 8;

impl DreamNode {
    pub(crate) fn has_active_dist_head(&self) -> bool {
        self.outbound_lanes.iter().any(|lane| lane.head.is_some())
    }

    pub(crate) fn any_peer_lane_busy(&self) -> bool {
        self.outbound_lanes
            .iter()
            .any(|lane| lane.head.is_some() || !lane.queue.is_empty())
    }

    pub(crate) fn lane_mut_or_insert(&mut self, peer: erly_symbols::Atom) -> usize {
        if let Some(pos) = self
            .outbound_lanes
            .iter()
            .position(|lane| lane.peer == peer)
        {
            pos
        } else {
            let idx = self.outbound_lanes.len();
            self.outbound_lanes.push(PeerOutboundLane {
                peer,
                head: None,
                queue: VecDeque::new(),
            });
            idx
        }
    }

    pub(crate) fn outbound_ingress_is_empty(&self) -> bool {
        self.outbound_ingress
            .as_ref()
            .is_none_or(OutboundDistIngress::is_empty)
    }

    /// Take the scheduler's next outbox batch, dialing first for the nodes its
    /// sends address.
    ///
    /// Asking for connections before the dial drain lets a send to a cold node
    /// ride the link it just brought up instead of waiting a cycle for it.
    /// Every claim goes through here: one taken without the dial is claimed
    /// without a link and completes as noconnection. A new claim is taken only
    /// when the previous one has fully drained, so every stamp in it is later
    /// than all that went before.
    async fn claim_next_outbox_batch(&mut self, scheduler: &mut Scheduler) {
        if !self.outbound_ingress_is_empty() {
            return;
        }
        request_autoconnect_for_pending_dist_sends(self, scheduler);
        drain_beam_connect_requests(self, scheduler).await;
        self.install_outbound_claim(claim_detached_outbox(scheduler));
    }

    /// Whether an original outbound head or suffix needs another driver turn.
    ///
    /// A parked process can leave bounded encoding or receipt work here. Retry
    /// refusal still needs scheduler and transport progress between turns.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_dist_outbound_pending(&self) -> bool {
        self.has_active_dist_head()
            || self
                .outbound_lanes
                .iter()
                .any(|lane| !lane.queue.is_empty())
            || self
                .outbound_ingress
                .as_ref()
                .is_some_and(|ingress| !ingress.is_empty())
    }

    /// How many outbound heads have been retired since the node was built.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_dist_heads_retired(&self) -> u64 {
        self.selected_dist_heads_retired
    }

    /// Take a claimed outbox as the durable, production-ordered ingress.
    ///
    /// A later claim cannot pass signals already waiting, so the caller
    /// installs only once the previous ingress has drained.
    pub(crate) fn install_outbound_claim(&mut self, claim: DetachedDistOutboxClaim) {
        if claim.is_empty() {
            return;
        }
        assert!(
            self.outbound_ingress_is_empty(),
            "a later outbound claim cannot pass the durable outbound FIFO"
        );
        self.outbound_ingress = Some(OutboundDistIngress::new(claim));
    }

    /// Reject unpublished distributed spawns before a restartable node stop.
    ///
    /// Scheduler homes can already be quiescent, so no further requester query
    /// may be required. The original head and suffix publish exact-reference
    /// noconnection replies through their existing ingress. Installed frames
    /// retain their connection-owned node-down completion.
    pub(crate) fn fail_unpublished_dist_spawns(&mut self, scheduler: &mut Scheduler) {
        for lane in &mut self.outbound_lanes {
            if let Some(head) = lane.head.take() {
                match head {
                    SelectedDistHead::Spawn(head)
                        if !matches!(
                            head.stage,
                            Some(SelectedDistSpawnStage::Installed { .. })
                        ) =>
                    {
                        let _ = head.fail_noconnection(scheduler);
                    }
                    other => lane.head = Some(other),
                }
            }
            let mut non_spawn = VecDeque::new();
            while let Some(signal) = lane.queue.pop_front() {
                match signal {
                    DistSignal::SpawnRequest(request) => {
                        let _ = SelectedDistSpawnHead::new(request).fail_noconnection(scheduler);
                    }
                    other => non_spawn.push_back(other),
                }
            }
            lane.queue = non_spawn;
        }
        let pending = self
            .outbound_ingress
            .as_mut()
            .map(OutboundDistIngress::take_spawn_requests)
            .unwrap_or_default();
        self.fail_unpublished_dist_spawn_requests(pending, scheduler);
    }

    /// Reject a detached unpublished spawn batch at the original stop owner.
    ///
    /// This consumes the existing queued requests without installing a second
    /// FIFO head or displacing an installed frame from its node-down owner.
    pub(crate) fn fail_unpublished_dist_spawn_requests(
        &mut self,
        pending: Vec<PendingDistSpawnRequest>,
        scheduler: &mut Scheduler,
    ) {
        for request in pending {
            let _ = SelectedDistSpawnHead::new(request).fail_noconnection(scheduler);
        }
    }

    /// Finish the original outbound sources under the final halt capability.
    /// A refused original native receipt retains the same source-free FIFO head.
    pub(crate) fn retire_selected_dist_terminal(&mut self, scheduler: &mut Scheduler) -> bool {
        assert!(matches!(
            scheduler.arc_environment().halt_cell.get(),
            Some((_, dreamvm_sched::HaltKind::Immediate))
        ));
        let mut lanes = std::mem::take(&mut self.outbound_lanes);
        let mut early_exit = false;
        for lane in &mut lanes {
            if let Some(head) = lane.head.take() {
                match head {
                    SelectedDistHead::Send(head) => {
                        if let Some(head) = head.retire_terminal(self, scheduler) {
                            lane.head = Some(SelectedDistHead::Send(head));
                            early_exit = true;
                            break;
                        }
                    }
                    other => retire_terminal_source(other),
                }
            }
            while let Some(signal) = lane.queue.pop_front() {
                if let Some(head) = retire_terminal_signal(self, signal, scheduler) {
                    lane.head = Some(head);
                    early_exit = true;
                    break;
                }
            }
            if early_exit {
                break;
            }
        }
        self.outbound_lanes = lanes;
        if early_exit {
            return false;
        }
        while let Some(signal) = self
            .outbound_ingress
            .as_mut()
            .and_then(OutboundDistIngress::next)
        {
            if let Some(head) = retire_terminal_signal(self, signal, scheduler) {
                let peer = match &head {
                    SelectedDistHead::Send(head) => match &head.target {
                        dreamvm_process::DistSendTarget::Pid { pid, .. } => pid.node_atom(),
                        dreamvm_process::DistSendTarget::AliasRef { alias, .. } => {
                            alias.node_atom()
                        }
                        dreamvm_process::DistSendTarget::RegName { node, .. } => {
                            node.atom().clone()
                        }
                    },
                    _ => unreachable!(),
                };
                let idx = self.lane_mut_or_insert(peer);
                self.outbound_lanes[idx].head = Some(head);
                return false;
            }
        }
        self.outbound_ingress = None;
        self.outbound_lanes.clear();
        true
    }

    async fn advance_peer_lane_controls(&mut self, lane_idx: usize, scheduler: &mut Scheduler) {
        while self.outbound_lanes[lane_idx].head.is_none() {
            let Some(signal) = self.outbound_lanes[lane_idx].queue.pop_front() else {
                break;
            };
            if is_head_kind(&signal) {
                self.outbound_lanes[lane_idx].head = Some(make_selected_dist_head(signal));
                break;
            }
            flush_inline_control(self, signal, scheduler).await;
        }
    }

    /// Run the signals at the front of each lane until one needs a head, and
    /// drain the ingress into per-peer lanes.
    ///
    /// Controls (links, exits, monitors, ...) complete inline. A send, group
    /// leader, spawn request or spawn reply installs as the head of its peer
    /// lane and stops that lane's walk, so nothing behind it reaches the wire
    /// first. Cross-peer work is partitioned into independent lanes so that a
    /// slow send to Peer B does not block Peer C. Barrier signals like
    /// `LinkExit` wait for all lanes to be idle.
    pub(crate) async fn advance_outbound_controls(&mut self, scheduler: &mut Scheduler) {
        for lane_idx in 0..self.outbound_lanes.len() {
            if self.outbound_lanes[lane_idx].head.is_none()
                && !self.outbound_lanes[lane_idx].queue.is_empty()
            {
                self.advance_peer_lane_controls(lane_idx, scheduler).await;
            }
        }

        while let Some(signal) = self
            .outbound_ingress
            .as_mut()
            .and_then(OutboundDistIngress::next)
        {
            if matches!(signal, DistSignal::LinkExit(_)) {
                if self.any_peer_lane_busy() {
                    self.outbound_ingress
                        .as_mut()
                        .expect("the ingress that yielded a signal still exists")
                        .retain_front(signal);
                    return;
                }
                let DistSignal::LinkExit(entry) = signal else {
                    unreachable!()
                };
                let inbox = scheduler.dist_inbox_sender();
                if let Err(entry) = flush_dist_link_exit(self, entry, &inbox).await {
                    self.outbound_ingress
                        .as_mut()
                        .expect("the ingress that yielded a signal still exists")
                        .retain_front(DistSignal::LinkExit(entry));
                    return;
                }
                continue;
            }

            let Some(peer) = signal_target_peer_atom(&signal) else {
                flush_inline_control(self, signal, scheduler).await;
                continue;
            };

            let lane_idx = self.lane_mut_or_insert(peer);
            if self.outbound_lanes[lane_idx].head.is_none()
                && self.outbound_lanes[lane_idx].queue.is_empty()
            {
                if is_head_kind(&signal) {
                    self.outbound_lanes[lane_idx].head = Some(make_selected_dist_head(signal));
                } else {
                    flush_inline_control(self, signal, scheduler).await;
                }
            } else {
                self.outbound_lanes[lane_idx].queue.push_back(signal);
            }
        }
        self.outbound_ingress = None;
    }

    /// Advance exactly one bounded step of each active outbound lane head.
    pub(crate) async fn drive_selected_dist_head_once(&mut self, scheduler: &mut Scheduler) {
        if self
            .outbound_lanes
            .iter()
            .any(|lane| matches!(lane.head, Some(SelectedDistHead::GroupLeader(_))))
        {
            drain_beam_connect_requests(self, scheduler).await;
        }

        let lane_count = self.outbound_lanes.len();
        for lane_idx in 0..lane_count {
            if lane_idx >= self.outbound_lanes.len() {
                break;
            }
            let Some(head) = self.outbound_lanes[lane_idx].head.take() else {
                continue;
            };
            let next = match head {
                SelectedDistHead::Send(head) => self.drive_selected_dist_send_head(head, scheduler),
                SelectedDistHead::GroupLeader(control) => self
                    .drive_selected_dist_group_leader_once(control, scheduler)
                    .map(SelectedDistHead::GroupLeader),
                SelectedDistHead::Spawn(head) => match head.drive(self, scheduler) {
                    SelectedDistSpawnDrive::Pending(head) => Some(SelectedDistHead::Spawn(head)),
                    SelectedDistSpawnDrive::Complete => None,
                },
                SelectedDistHead::SpawnReply(head) => match head.drive(self, scheduler) {
                    SelectedDistSpawnReplyDrive::Pending(head) => {
                        Some(SelectedDistHead::SpawnReply(head))
                    }
                    SelectedDistSpawnReplyDrive::Complete => None,
                },
            };
            if next.is_none() {
                self.selected_dist_heads_retired += 1;
                self.advance_peer_lane_controls(lane_idx, scheduler).await;
            } else {
                self.outbound_lanes[lane_idx].head = next;
            }
        }

        if !self.outbound_ingress_is_empty() && !self.any_peer_lane_busy() {
            self.advance_outbound_controls(scheduler).await;
        }

        self.outbound_lanes
            .retain(|lane| lane.head.is_some() || !lane.queue.is_empty());
    }

    /// Take consecutive turns of a send head while each one advances it.
    ///
    /// A send passes through several stages (encode, frame source, prepared
    /// frame, installed). Each stage is still one bounded turn, but a turn that
    /// moved the head to another stage leaves nothing to wait for, so the next
    /// turn follows at once instead of costing a whole drive cycle. A turn that
    /// leaves the stage unchanged is a refusal or a wait on the transport and
    /// ends the run, as does the turn cap, so other work is never starved.
    /// Encoding stages advance their session within one stage and so count as
    /// progress until the cap. The terminal receipt is the publication of the
    /// original sender's acknowledgement and stays a turn of its own.
    fn drive_selected_dist_send_head(
        &mut self,
        mut head: SelectedDistSendHead,
        scheduler: &mut Scheduler,
    ) -> Option<SelectedDistHead> {
        for _ in 0..SELECTED_DIST_SEND_TURNS_PER_DRIVE {
            let before = head.stage_kind();
            head = match head.drive(self, scheduler) {
                SelectedDistHeadDrive::Complete => return None,
                SelectedDistHeadDrive::Pending(head) => head,
            };
            if head.is_terminal_receipt() || (head.stage_kind() == before && !head.is_encoding()) {
                break;
            }
        }
        Some(SelectedDistHead::Send(head))
    }

    /// Advance exactly one canonical control while preserving resource refusals.
    fn drive_selected_dist_group_leader_once(
        &mut self,
        head: PendingDistGroupLeader,
        scheduler: &mut Scheduler,
    ) -> Option<PendingDistGroupLeader> {
        if head.completion.is_cancelled() {
            return None;
        }
        if !self.is_connected(&head.target_node)
            && scheduler.connect_state().is_pending(&head.target_node)
        {
            return Some(head);
        }
        match self.send_group_leader(&head) {
            Err(error) if error.is_retryable() => Some(head),
            result => {
                let inbox = scheduler.dist_inbox_sender();
                // Publish park/resume notices before waking the native trap.
                // An installed failure never replays its control frame.
                self.drain_busy_dist_suspends(&inbox);
                if let Err(error) = result {
                    quarantine_uncertain_connection(self, &head.target_node, &inbox);
                    tracing::debug!(target: "dreamvm_node::group_leader", peer = %head.target_node, ?error, "group control retired after connection failure");
                }
                self.drain_busy_dist_resumes(&inbox);
                head.completion.complete();
                None
            }
        }
    }
}

fn is_head_kind(signal: &OutboundDistSignal) -> bool {
    matches!(
        signal,
        DistSignal::Send(_)
            | DistSignal::GroupLeader(_)
            | DistSignal::SpawnRequest(_)
            | DistSignal::SpawnReply(_)
    )
}

fn make_selected_dist_head(signal: OutboundDistSignal) -> SelectedDistHead {
    match signal {
        DistSignal::Send(send) => SelectedDistHead::Send(SelectedDistSendHead::new(send)),
        DistSignal::GroupLeader(control) => SelectedDistHead::GroupLeader(control),
        DistSignal::SpawnRequest(request) => {
            SelectedDistHead::Spawn(SelectedDistSpawnHead::new(request))
        }
        DistSignal::SpawnReply(reply) => {
            SelectedDistHead::SpawnReply(SelectedDistSpawnReplyHead::new(reply))
        }
        _ => unreachable!("make_selected_dist_head called on non-head signal"),
    }
}

fn signal_target_peer_atom(signal: &OutboundDistSignal) -> Option<erly_symbols::Atom> {
    match signal {
        DistSignal::Send(send) => match &send.target {
            DistSendTarget::Pid { pid, .. } => Some(pid.node_atom()),
            DistSendTarget::AliasRef { alias, .. } => Some(alias.node_atom()),
            DistSendTarget::RegName { node, .. } => Some(node.atom().clone()),
        },
        DistSignal::GroupLeader(control) => Some(control.target_node.as_atom().clone()),
        DistSignal::SpawnRequest(request) => Some(request.target_node.as_atom().clone()),
        DistSignal::SpawnReply(reply) => Some(reply.peer_node.as_atom().clone()),
        DistSignal::Link(entry) => Some(entry.target_node.as_atom().clone()),
        DistSignal::Unlink(entry) => Some(entry.target_node.as_atom().clone()),
        DistSignal::Exit(entry) => Some(entry.target_node.as_atom().clone()),
        DistSignal::OffVmDemonitor(entry) => Some(entry.target_node.as_atom().clone()),
        DistSignal::Monitor(entry) => Some(entry.target.node_atom()),
        DistSignal::Demonitor(entry) => Some(entry.target.node_atom()),
        DistSignal::OffVmMonitor(entry) => Some(entry.target.node_atom()),
        DistSignal::RelationshipNoproc(entry) => match entry {
            PendingDistRelationshipNoproc::Link { remote, .. } => Some(remote.node_atom()),
            PendingDistRelationshipNoproc::Monitor { watcher, .. }
            | PendingDistRelationshipNoproc::MonitorName { watcher, .. } => {
                Some(watcher.node_atom())
            }
        },
        DistSignal::SpawnLink(entry) => Some(entry.peer_node.as_atom().clone()),
        DistSignal::SpawnMonitor(entry) => Some(entry.peer_node.as_atom().clone()),
        DistSignal::LinkExit(_) => None,
    }
}

async fn flush_inline_control(
    node: &mut DreamNode,
    signal: OutboundDistSignal,
    scheduler: &mut Scheduler,
) {
    match signal {
        DistSignal::Link(entry) => flush_dist_link(node, entry, scheduler).await,
        DistSignal::Unlink(entry) => {
            let inbox = scheduler.dist_inbox_sender();
            flush_dist_unlink(node, entry, &inbox).await;
        }
        DistSignal::Monitor(entry) => flush_dist_monitor(node, entry, scheduler).await,
        DistSignal::Demonitor(entry) => {
            let inbox = scheduler.dist_inbox_sender();
            flush_dist_demonitor(node, entry, &inbox).await;
        }
        DistSignal::Exit(entry) => {
            let inbox = scheduler.dist_inbox_sender();
            flush_dist_exit(node, entry, &inbox).await;
        }
        DistSignal::RelationshipNoproc(entry) => {
            let inbox = scheduler.dist_inbox_sender();
            flush_dist_relationship_noproc(node, entry, &inbox).await;
        }
        DistSignal::SpawnLink(entry) => flush_dist_spawn_link(node, entry, scheduler).await,
        DistSignal::SpawnMonitor(entry) => {
            flush_dist_spawn_monitor(node, entry, scheduler).await;
        }
        DistSignal::OffVmMonitor(entry) => {
            flush_dist_off_vm_channel_monitor(node, entry, scheduler).await;
        }
        DistSignal::OffVmDemonitor(entry) => {
            flush_dist_off_vm_channel_demonitor(node, entry, scheduler).await;
        }
        DistSignal::LinkExit(entry) => {
            let inbox = scheduler.dist_inbox_sender();
            let _ = flush_dist_link_exit(node, entry, &inbox).await;
        }
        DistSignal::Send(_)
        | DistSignal::GroupLeader(_)
        | DistSignal::SpawnRequest(_)
        | DistSignal::SpawnReply(_) => {
            unreachable!("flush_inline_control called on head signal");
        }
    }
}

fn retire_terminal_signal(
    node: &mut DreamNode,
    signal: OutboundDistSignal,
    scheduler: &mut Scheduler,
) -> Option<SelectedDistHead> {
    match signal {
        DistSignal::Send(send) => {
            if let Some(head) =
                SelectedDistSendHead::new_terminal(send).retire_terminal(node, scheduler)
            {
                return Some(SelectedDistHead::Send(head));
            }
        }
        DistSignal::SpawnRequest(request) => retire_selected_dist_spawn_request(request),
        DistSignal::Exit(entry) => retire_terminal_exit(entry.reason, entry.trace_token),
        DistSignal::LinkExit(entry) => retire_terminal_link_exit(entry),
        DistSignal::SpawnLink(entry) => {
            if let DetachedDistSpawnLinkOutcome::Exit(reason) = entry.outcome {
                retire_selected_owned(reason);
            }
        }
        other => retire_terminal_source(other),
    }
    None
}

/// Send one monitor setup collected from any scheduler.
///
/// A BIF cannot reach a peer connection, so a remote-pid target gets parked on
/// the scheduler's outbound queue and routed here in production order:
///
/// - Calls `DreamNode::send_monitor_p(target_node, &watcher, &target,
///   ref)`, emitting the wire DOP_MONITOR_P and recording the local-origin
///   monitor in the connection's `local_monitors` table so a later
///   DOP_MONITOR_P_EXIT / nodedown can fire a DOWN to the watcher.
/// - If `send_monitor_p` returns `Ok(false)` (peer not connected) or
///   errors (transport failure), delivers an immediate
///   `{'DOWN', Ref, process, Target, noconnection}` to the watcher,
///   matching OTP's behaviour for monitoring a pid on an unreachable
///   node (the `erts_dsig_send_monitor` error path).
///
/// The publishing scheduler has already discarded entries whose watcher died
/// before publication. If setup fails, the coordinator applies a detached
/// `MonitorPExit`; the scheduler's ordinary forward-on-miss path routes it to
/// the watcher's current owner. A transport error also retires the peer: the
/// control lane rejected a frame while the pool still advertised that
/// connection, so later relationships cannot safely reuse it.
pub(crate) async fn flush_dist_monitor(
    node: &mut DreamNode,
    mut entry: PendingDistMonitor,
    scheduler: &mut Scheduler,
) {
    let peer_node = NodeName::from_atom(entry.target.node_atom()).ok();
    let current_epoch = peer_node
        .as_ref()
        .and_then(|peer| node.selected_dist_spawn_connection_epoch(peer));
    if entry.connection_epoch.is_none() {
        // A cold request chooses its first actual controller exactly once.
        entry.connection_epoch = current_epoch.clone();
    }
    let result = match (peer_node.as_ref(), current_epoch.as_ref()) {
        (Some(peer_node), Some(current_epoch))
            if entry.connection_epoch.as_ref() == Some(current_epoch) =>
        {
            node.send_monitor_p_to_node(
                peer_node,
                &entry.watcher,
                &entry.target,
                entry.ref_.clone(),
            )
            .await
        }
        _ => Ok(false),
    };
    let delivered = match result {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            if matches!(&error, NodeCoordError::Transport(_)) {
                let peer_node = peer_node
                    .as_ref()
                    .expect("a transport failure follows successful node-name parsing");
                let inbox = scheduler.dist_inbox_sender();
                quarantine_uncertain_connection(node, peer_node, &inbox);
            }
            tracing::debug!(
                target: "dreamvm_node::dist_monitor",
                target_node = %entry.target.node_atom(),
                %error,
                "send_monitor_p failed; transport failures retire the peer"
            );
            false
        }
    };
    if !delivered {
        let object = match entry.target {
            dreamvm_process::DistMonitorTarget::Name { name, .. } => {
                DistMonitorObject::Name(name.as_str().to_owned())
            }
            dreamvm_process::DistMonitorTarget::Pid(pid) => DistMonitorObject::Pid(pid),
        };

        publish_selected_noconnection_monitor_exit(scheduler, entry.watcher, entry.ref_, object);
    }
}

/// Bind inbound registered-name monitors after the scheduler has resolved the
/// name and before local-exit fanout consults the connection monitor table.
fn flush_pending_dist_name_monitor_binds(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_name_monitor_binds();
    for entry in pending {
        node.bind_inbound_name_monitor(&entry.peer_node, &entry.ref_, entry.target);
    }
}

/// Send one monitor teardown collected from any scheduler, via
/// `DreamNode::send_demonitor_p_target` (which emits the wire DOP_DEMONITOR_P
/// and removes the local-origin entry from the connection's `local_monitors`
/// table). If the peer is no longer connected the dist substrate has already
/// cleaned up via the nodedown synthesis path (`nodedown_fanout`'s walk over
/// `local_monitors`); the `Ok(false)` is silently absorbed since there is no
/// peer to inform.
///
/// A transport error leaves local `monitors_out` cleared but the wire frame
/// unsent and remote `monitors_in` dirty. The connection is therefore
/// retired through the ordinary nodedown path instead of remaining visible
/// with asymmetric relationship state.
pub(crate) async fn flush_dist_demonitor(
    node: &mut DreamNode,
    entry: PendingDistDemonitor,
    inbox: &DistInboxSender,
) {
    let target_node = entry.target.node_atom();
    let peer_node = NodeName::from_atom(target_node.clone()).ok();
    match node
        .send_demonitor_p_target(&entry.watcher, &entry.target, &entry.ref_)
        .await
    {
        Ok(_) => {}
        Err(e) => {
            if let Some(peer_node) = peer_node.as_ref() {
                quarantine_uncertain_connection(node, peer_node, inbox);
            }
            tracing::debug!(
                target: "dreamvm_node::dist_demonitor",
                target_node = %target_node,
                error = %e,
                "send_demonitor_p transport error; peer retired"
            );
        }
    }
}

/// Send one link setup collected from any scheduler via `DreamNode::send_link`,
/// which emits `DOP_LINK` and records the `(local, remote)` pair in the
/// connection's link table.
///
/// The BIF has already recorded the local link half. If the peer is not
/// connected, the driver delivers an immediate local `noconnection` link-exit
/// to the linker, matching OTP's
/// `erts_proc_sig_send_link_exit_noconnection` path. The stale local link half
/// is inert and is cleared by a later relink or process exit.
///
/// A failed setup is applied as a targeted distribution event. The scheduler's
/// owner check forwards that completion through the destination inbox if the
/// linker belongs to another worker after publishing the intent. A transport
/// error first retires the peer whose control lane rejected the link, while a
/// genuinely missing peer remains the ordinary `Ok(false)` completion.
pub(crate) async fn flush_dist_link(
    node: &mut DreamNode,
    entry: PendingDistLink,
    scheduler: &mut Scheduler,
) {
    let delivered = match node
        .send_link(&entry.target_node, &entry.local, &entry.remote)
        .await
    {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            let inbox = scheduler.dist_inbox_sender();
            quarantine_uncertain_connection(node, &entry.target_node, &inbox);
            tracing::debug!(
                target: "dreamvm_node::dist_link",
                target_node = %entry.target_node,
                %error,
                "send_link transport error; peer retired"
            );
            false
        }
    };
    if !delivered {
        deliver_noconnection_link_exit(&entry.local, &entry.remote, scheduler);
    }
}

/// Queue the local half of a failed remote-link establishment.
fn deliver_noconnection_link_exit(local: &DreamPid, remote: &DreamPid, scheduler: &mut Scheduler) {
    {
        scheduler.dist_inbox_sender().push(DistEvent::Exit {
            to: local.clone(),
            from: remote.clone(),
            envelope: SelectedEtfExitEnvelope::new(SelectedEtfExitReason::Noconnection, None),
            link_exit: true,
        });
        scheduler.dist_inbox_notify().notify_one();
    }
}

/// Send one best-effort exit signal collected from any scheduler via
/// `DreamNode::send_exit2` (which emits `DOP_EXIT2`). `exit/2` is not
/// link-propagated and has no local bookkeeping.
///
/// `PendingDistExit` owns a detached reason and creates no local relationship,
/// so delivery has no process-owner completion. A missing peer or source
/// preparation failure is logged and dropped, matching remote `erlang:exit/2`.
/// A physical transport failure retires the uncertain peer and its relationship
/// state before the best-effort signal is forgotten.
pub(crate) async fn flush_dist_exit(
    node: &mut DreamNode,
    entry: PendingDistExit,
    inbox: &DistInboxSender,
) {
    use dreamvm_process::DistExitTarget;

    let PendingDistExit {
        target_node,
        from,
        to,
        reason,

        trace_token,
        priority,
    } = entry;
    // Pid target -> DOP_EXIT2; alias (ref) target -> DOP_ALTACT_SIG_SEND
    // exit. OTP `send_exit_signal_bif` routes both through
    // `erts_dsig_send_exit2`.

    let result = match to {
        DistExitTarget::Pid(to) => {
            node.send_exit2_owned_with_token(
                &target_node,
                &from,
                &to,
                reason,
                trace_token,
                priority,
            )
            .await
        }
        DistExitTarget::Alias(alias) => {
            node.send_exit2_alias_owned_with_token(
                &target_node,
                &from,
                &alias,
                reason,
                trace_token,
                priority,
            )
            .await
        }
    };
    match result {
        Ok(_) => {}
        Err(NodeCoordError::Transport(
            error @ (dreamvm_distribution::DistError::Connection(_)
            | dreamvm_distribution::DistError::Tls(_)),
        )) => {
            quarantine_uncertain_connection(node, &target_node, inbox);
            tracing::debug!(
                target: "dreamvm_node::dist_exit",
                target_node = %target_node,
                %error,
                "send_exit2 transport failed; peer retired"
            );
        }
        Err(error) => tracing::debug!(
            target: "dreamvm_node::dist_exit",
            target_node = %target_node,
            %error,
            "send_exit2 source could not be prepared"
        ),
    }
}

/// Resolve one queued inbound link or monitor with `noproc` before the
/// generic local-exit fanout reads the same connection tables. OTP handles
/// these queued relationship signals in `erts_proc_sig_handle_exit`;
/// established relationships remain for the following actual-reason fanout.
pub(crate) async fn flush_dist_relationship_noproc(
    node: &mut DreamNode,
    entry: PendingDistRelationshipNoproc,
    inbox: &DistInboxSender,
) {
    let peer_node = match &entry {
        PendingDistRelationshipNoproc::Link { remote, .. } => remote.node_atom(),
        PendingDistRelationshipNoproc::Monitor { watcher, .. }
        | PendingDistRelationshipNoproc::MonitorName { watcher, .. } => watcher.node_atom(),
    };
    let peer_node = NodeName::from_atom(peer_node).ok();
    let result = match &entry {
        PendingDistRelationshipNoproc::Link { local, remote } => {
            node.send_queued_link_noproc(local, remote).await
        }
        PendingDistRelationshipNoproc::Monitor {
            local: _,
            watcher,
            ref_,
        } => node.send_queued_monitor_noproc(watcher, ref_).await,
        PendingDistRelationshipNoproc::MonitorName {
            name: _,
            watcher,
            ref_,
        } => node.send_queued_monitor_noproc(watcher, ref_).await,
    };
    if let Err(error) = result {
        if let Some(peer_node) = peer_node.as_ref() {
            quarantine_uncertain_connection(node, peer_node, inbox);
        }
        tracing::debug!(
            target: "dreamvm_node::dist_exit",
            relationship = ?entry,
            %error,
            "queued distribution relationship noproc transport failed; peer retired"
        );
    }
}

/// Send the reverse link-death fanout of one local exit via
/// `DreamNode::flush_local_link_exit_owned` (which emits the reverse `DOP_EXIT`
/// link-death frame to every remote peer that linked to the dead pid, and
/// drops the connection-level `dist_links` entries). Parked by
/// `ProcessTable::exit_process` when a dying process had a remote link; the
/// local link/monitor half already ran in the scheduler. A transport error to
/// one peer is logged, not fatal (the other peers were still notified).
///
/// A refusal to admit failed-peer bookkeeping happens before the first
/// connection is touched, and returns the unattempted entry so the ingress can
/// retry it at the front.
#[allow(
    clippy::result_large_err,
    reason = "refusal returns the unattempted PendingDistLinkExit by value without heap allocation"
)]
pub(crate) async fn flush_dist_link_exit(
    node: &mut DreamNode,
    entry: PendingDistLinkExit,
    inbox: &DistInboxSender,
) -> Result<(), PendingDistLinkExit> {
    let Ok(admission) = node.prepare_reverse_exit_fanout() else {
        return Err(entry);
    };
    let PendingDistLinkExit {
        pid,
        reason,
        trace_token,
    } = entry;

    let result = node
        .flush_local_link_exit_owned(admission, &pid, reason, trace_token)
        .await;
    match result {
        Ok(failures) => {
            for failure in failures {
                quarantine_uncertain_connection(node, &failure.peer, inbox);
                tracing::debug!(
                    target: "dreamvm_node::dist_exit",
                    pid = ?pid,
                    peer = %failure.peer,
                    error = %failure.error,
                    "reverse link-exit transport failed; exact uncertain peer retired"
                );
            }
        }
        Err(error) => {
            tracing::debug!(
                target: "dreamvm_node::dist_exit",
                pid = ?pid,
                %error,
                "reverse link-exit source conversion rejected before peer fanout"
            );
        }
    }
    Ok(())
}

/// Send one unlink handshake via `DreamNode::send_unlink` (which emits
/// `DOP_UNLINK_ID` and removes the `(local, remote)` pair from the
/// connection's `dist_links` table). The local link half stays in
/// `Process.links` until the inbound `DOP_UNLINK_ID_ACK` clears it. An
/// unreachable peer (`Ok(false)`) drops the frame; no ack arrives and the link
/// is torn down by the eventual nodedown `noconnection` path.
pub(crate) async fn flush_dist_unlink(
    node: &mut DreamNode,
    entry: PendingDistUnlink,
    inbox: &DistInboxSender,
) {
    match node
        .send_unlink(&entry.target_node, entry.id, &entry.local, &entry.remote)
        .await
    {
        Ok(_) => {}
        Err(e) => {
            quarantine_uncertain_connection(node, &entry.target_node, inbox);
            tracing::debug!(
                target: "dreamvm_node::dist_unlink",
                target_node = %entry.target_node,
                error = %e,
                "send_unlink transport error; peer retired"
            );
        }
    }
}

/// Deliver `{Tag, Ref, error, noconnection}` to a process waiting for a remote
/// spawn reply that will never arrive (the target node has no live connection
/// and could not be connected, e.g. it was never connected or is unreachable).
///
/// This is the local synthesis of OTP's `send_error` path in
/// `erts_internal_dist_spawn_request_4` (the `noconnection:` -> `send_error:`
/// arm): when `erts_dsig_prepare` reports `NOT_ALIVE` / `NOT_CONNECTED`
/// the emulator delivers a LOCAL spawn-reply error to the requester via
/// `erts_send_local_spawn_reply(..., tag, ref, am_noconnection, am_undefined)`
/// (which builds `TUPLE4(tag, ref, am_error, result)`),
/// gated by `!(monitor_oflags & ERTS_ML_FLG_SPAWN_NO_EMSG)`. Crucially it uses
/// the request's `tag` (the `{reply_tag, T}` value, default `spawn_reply`), and
/// NO origin monitor / DOWN is created on
/// this path (the monitor is only created in the `CONNECTED`/`PENDING` arm).
///
/// The bug this closes: `erpc:multicall([Up, Down], M, F, A)` to a
/// never-connected `Down` issues `spawn_request(Down, ..., [{reply, error_only},
/// {reply_tag, T}, {monitor, [{tag, T}]}])` and its collection `receive` matches
/// `{T, ReqId, error, Reason}` (the custom `reply_tag` `T`, a per-call ref).
/// Synthesising a literal `{spawn_reply, ...}` here never matched that receive,
/// so the collection blocked forever. The single-node `erpc:call(Down, ...)`
/// path matched because IT uses the default `spawn_reply` tag.
///
/// Mirrors the initiator-side reply-state consumption in `dreamvm-sched`'s
/// inbound `DistEvent::SpawnReply` handler (`run_loop/drain.rs`): look up +
/// REMOVE the requester's pending reply state keyed by the spawn ref, honour `no_emsg`
/// (suppress the error reply under `success_only` / `no`), and use the recorded
/// `reply_tag`. Absent state is stale and is dropped. Abandoned requests never
/// reach here: the abandon BIF removes an unflushed request first.
fn deliver_noconnection_spawn_reply(
    to: DreamPid,
    request_ref: dreamvm_term::Ref,
    scheduler: &mut Scheduler,
) {
    use dreamvm_resources::DistEvent;
    // Enter through the same scheduler-owned event path as a wire reply. The
    // requester may belong to another worker while this async send attempt is in
    // flight, so only apply-time routing may inspect its reply policy or
    // abandonment marker. The event reaches the fixed owner before those
    // effects run.
    scheduler.dist_inbox_sender().push(DistEvent::SpawnReply {
        to: to.clone(),
        request_id: request_ref,
        ok: false,
        pid: to,
        error_reason: "noconnection".to_owned(),
        link: false,
        monitor: false,
        trace_token: None,
    });
    scheduler.dist_inbox_notify().notify_one();
}

/// Record one successful distributed-spawn monitor on its connection.
///
/// The reply already installed the requester-side monitor in the process
/// table; this adds the connection-level entry that node-down teardown reads,
/// which the link half has always had and the monitor half did not. A reply
/// that lands after the peer already left the pool gets the same immediate
/// `noconnection` DOWN that [`flush_dist_monitor`] delivers for a monitor
/// whose setup could not be sent.
pub(crate) async fn flush_dist_spawn_monitor(
    node: &mut DreamNode,
    entry: PendingDistSpawnMonitor,
    scheduler: &mut Scheduler,
) {
    if entry.connection_epoch.as_ref().is_some_and(|epoch| {
        node.selected_dist_spawn_connection_epoch(&entry.peer_node)
            .as_ref()
            == Some(epoch)
    }) && node.bind_spawn_reply_monitor(
        &entry.peer_node,
        entry.ref_.clone(),
        entry.watcher.clone(),
        &entry.child,
    ) {
        return;
    }
    tracing::trace!(
        target: "dreamvm_node::dist_spawn_monitor",
        peer_node = %entry.peer_node,
        "spawn reply monitor arrived after disconnect; delivering noconnection DOWN"
    );

    publish_selected_noconnection_monitor_exit(
        scheduler,
        entry.watcher,
        entry.ref_,
        DistMonitorObject::Pid(entry.child),
    );
}

fn publish_selected_noconnection_monitor_exit(
    scheduler: &Scheduler,
    watcher: DreamPid,
    ref_: dreamvm_term::Ref,
    object: DistMonitorObject,
) {
    scheduler.dist_inbox_sender().push(DistEvent::MonitorPExit {
        recipient: DistMonitorRecipient::Process(watcher),
        ref_,
        from: object,
        reason: SelectedEtfExitReason::Noconnection,
    });
    scheduler.dist_inbox_notify().notify_one();
}

/// Reconcile one successful distributed-spawn link with the connection.
///
/// A successful bind runs in production order, so a requester that exits in
/// the same scheduler batch first binds the confirmed child and then sends it
/// the requester's actual exit reason. Abandoned requests instead send the
/// child an immediate `DOP_EXIT` with reason `abandoned` and retain no
/// connection link.
async fn flush_dist_spawn_link(
    node: &mut DreamNode,
    entry: DetachedDistSpawnLink,
    scheduler: &mut Scheduler,
) {
    let matching_epoch = entry.connection_epoch.as_ref().is_some_and(|epoch| {
        node.selected_dist_spawn_connection_epoch(&entry.peer_node)
            .as_ref()
            == Some(epoch)
    });
    if !matching_epoch {
        match entry.outcome {
            DetachedDistSpawnLinkOutcome::Bind => {
                deliver_noconnection_link_exit(&entry.requester, &entry.child, scheduler);
            }
            DetachedDistSpawnLinkOutcome::Exit(reason) => {
                if retire_selected_owned(reason) {
                    tracing::error!(
                        target: "dreamvm_node::dist_spawn_link",
                        "displaced spawn link cleanup contains a retirement panic"
                    );
                }
            }
        }
        return;
    }
    match entry.outcome {
        DetachedDistSpawnLinkOutcome::Exit(reason) => {
            let result = node
                .send_spawn_link_exit_owned(
                    &entry.peer_node,
                    &entry.requester,
                    &entry.child,
                    reason,
                )
                .await;
            match result {
                Ok(_) => {}
                Err(NodeCoordError::Transport(
                    error @ (dreamvm_distribution::DistError::Connection(_)
                    | dreamvm_distribution::DistError::Tls(_)),
                )) => {
                    let inbox = scheduler.dist_inbox_sender();
                    quarantine_uncertain_connection(node, &entry.peer_node, &inbox);
                    tracing::debug!(
                        target: "dreamvm_node::dist_spawn_link",
                        peer_node = %entry.peer_node,
                        %error,
                        "spawn link cleanup transport failed; peer retired"
                    );
                }
                Err(error) => tracing::debug!(
                    target: "dreamvm_node::dist_spawn_link",
                    peer_node = %entry.peer_node,
                    %error,
                    "spawn link cleanup could not be prepared"
                ),
            }
        }
        DetachedDistSpawnLinkOutcome::Bind => {
            if !node.bind_spawn_reply_link(&entry.peer_node, &entry.requester, &entry.child) {
                deliver_noconnection_link_exit(&entry.requester, &entry.child, scheduler);
                tracing::trace!(
                    target: "dreamvm_node::dist_spawn_link",
                    peer_node = %entry.peer_node,
                    "spawn reply link arrived after disconnect; queued local noconnection exit"
                );
            }
        }
    }
}

#[cfg(test)]
mod outbound_order_tests;

#[cfg(test)]
mod selected_tests {
    use super::*;

    pub(super) fn selected_test_bif_table() -> dreamvm_bif_erlang::BifTable {
        use dreamvm_bif_erlang::BifTable;
        use dreamvm_bif_traits::{
            BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall,
        };
        use dreamvm_bif_traits::{BifCostMetadata, BifVisibility};
        use dreamvm_term::BifResolver;

        fn unexpected_fixture_bif<'call>(
            call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            call.raise(ExceptionSpec::Badarg)
                .expect("fixture-only selected terminal installs")
        }

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let missing = dreamvm_bif_erlang::CANONICAL_BIFS
            .iter()
            .copied()
            .filter(|&(module, function, arity)| {
                let module = erly_symbols::Atom::known(module);
                let function = erly_symbols::Atom::known(function);
                bifs.resolve_bif(&module, &function, arity).is_none()
                    && bifs
                        .resolve_process_bif_index(&module, &function, arity)
                        .is_none()
            })
            .map(|(module, function, arity)| BifRegistration {
                module,
                function,
                arity,
                cost_model: BifCostModel::Constant(1),
                func: unexpected_fixture_bif,
                cost_metadata: BifCostMetadata::legacy(),
                capability: None,
                visibility: BifVisibility::Public,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: module_path!(),
            })
            .collect::<Vec<_>>();
        bifs.extend_entries(missing);

        bifs
    }

    #[test]
    fn spawn_reset_retains_the_original_magic_save_prefix_and_tail() {
        use std::sync::{Arc, Mutex};
        struct Save {
            id: u32,
            calls: Arc<Mutex<Vec<u32>>>,
        }
        fn publish(
            opaque: &Arc<dyn std::any::Any + Send + Sync>,
            _: &DreamRef,
        ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
            let source = opaque
                .downcast_ref::<Save>()
                .expect("original hook payload");
            source.calls.lock().expect("hook log").push(source.id);
            Ok(())
        }
        fn encode(
            state: &dreamvm_process::ProcessState,
            ids: &[u32],
            calls: &Arc<Mutex<Vec<u32>>>,
        ) -> SelectedEncodedOwnedSource {
            let sources = ids
                .iter()
                .map(|&id| {
                    (
                        state
                            .identity_domain()
                            .mint_ref([id, 0, 0])
                            .expect("original magic identity"),
                        dreamvm_term::MagicPayload::with_save_hook(
                            Arc::new(Save {
                                id,
                                calls: Arc::clone(calls),
                            }),
                            publish,
                        ),
                    )
                })
                .collect::<Vec<_>>();
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
                let values = sources
                    .into_iter()
                    .map(|(reference, payload)| builder.magic_reference(reference, payload))
                    .collect::<Result<Vec<_>, _>>()?;
                let value = builder.tuple(&values)?;
                builder.select_result(value)
            })
            .expect("original magic graph plan");
            let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                state.term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| state.arc_atom_table().intern(atom.as_str()),
            )
            .expect("original magic graph");
            assert!(!incident);
            let mut session = SelectedOwnedEtfEncodeSession::new_with_wire_limit(source, 4096);
            for _ in 0..100 {
                match session.resume(16) {
                    SelectedOwnedEtfEncodeProgress::Pending { session: next, .. } => session = next,
                    SelectedOwnedEtfEncodeProgress::NeedCapacity {
                        session: mut next,
                        required,
                        ..
                    } => {
                        next.reserve_work_capacity(required)
                            .expect("original encoder capacity");
                        session = next;
                    }
                    SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } => {
                        let (source, chunks, saves) = encoded.into_parts();
                        return SelectedEncodedOwnedSource {
                            source,
                            chunks,
                            saves,
                        };
                    }
                    SelectedOwnedEtfEncodeProgress::Failed { error, .. } => {
                        panic!("original magic encode: {error:?}")
                    }
                }
            }
            panic!("finite magic graph encoding must complete");
        }
        for reset_after in [1, 4] {
            let state = dreamvm_process::ProcessState::new_with_runtime_limits(
                Arc::new(dreamvm_atom_table::AtomTable::default()),
                Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
                Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
                dreamvm_process::ProcessLimit::default(),
            );
            let calls = Arc::new(Mutex::new(Vec::new()));
            let options = encode(&state, &[1, 2], &calls);
            let token = encode(&state, &[3], &calls);
            let arguments = encode(&state, &[4, 5], &calls);
            assert!(calls.lock().expect("hook log").is_empty());
            let sender = state
                .identity_domain()
                .mint_pid(1, 0)
                .expect("original sender");
            let connection = erly_erldist::Connection::establish(
                erly_erldist::DFlags::default().set(erly_erldist::DFlag::Spawn),
                1,
                1,
            );
            let request = PreparedDistSpawnRequest::new(
                state
                    .identity_domain()
                    .mint_ref([6, 0, 0])
                    .expect("original request")
                    .to_erly(),
                sender.to_erly(),
                sender.to_erly(),
                erly_symbols::Atom::known("worker"),
                erly_symbols::Atom::known("start"),
                1,
                PreencodedEtfTerm::try_from_segments(options.chunks).expect("options"),
                PreencodedEtfTerm::try_from_segments(arguments.chunks).expect("arguments"),
            )
            .with_trace_token(PreencodedEtfTerm::try_from_segments(token.chunks).expect("token"));
            let mut frame = connection
                .prepare_preencoded_spawn_request(request)
                .expect("original frame");
            let mut retained = SelectedDistSpawnRetainedSources {
                options: options.source,
                arguments: arguments.source,
                token_label: Some(token.source),
                option_saves: options.saves.into_iter(),
                token_saves: token.saves.into_iter(),
                argument_saves: arguments.saves.into_iter(),
                retirement_incident: false,
            };
            let generation = state.seq_trace_generation();
            let mut metadata = dreamvm_process::ResidentSeqTraceMetadata::new_unadmitted(
                7, 43, true, true, false, false, false, false, None,
            );
            metadata.admit_destination(&generation);
            for _ in 0..reset_after {
                assert!(matches!(
                    retained.publish_one_magic_reference(),
                    Err(SelectedDistPublicationFailure::More)
                ));
            }
            generation.advance().expect("original reset");
            assert!(!metadata.is_current());
            retained.discard_obsolete_token(frame.take_trace_token_before_write());
            for _ in 0..5 {
                match retained.publish_one_magic_reference() {
                    Ok(()) => break,
                    Err(SelectedDistPublicationFailure::More) => continue,
                    _ => panic!("original remaining hooks must publish"),
                }
            }
            assert_eq!(
                calls.lock().expect("hook log").as_slice(),
                if reset_after == 1 {
                    &[1, 2, 4, 5][..]
                } else {
                    &[1, 2, 3, 4, 5][..]
                }
            );
            assert_eq!(
                retained.option_saves.len()
                    + retained.token_saves.len()
                    + retained.argument_saves.len(),
                0
            );
            drop(frame);
            retained.retire();
        }
    }

    fn send_head(node: &DreamNode) -> Option<&SelectedDistSendHead> {
        node.outbound_lanes
            .iter()
            .find_map(|lane| match lane.head.as_ref() {
                Some(SelectedDistHead::Send(head)) => Some(head),
                _ => None,
            })
    }

    /// Install the next ingress signal if no head is active, then advance the
    /// head by exactly one bounded step.
    async fn drive_head_once(node: &mut DreamNode, scheduler: &mut Scheduler) {
        node.advance_outbound_controls(scheduler).await;
        node.drive_selected_dist_head_once(scheduler).await;
    }

    fn selected_receive_scenario() -> (
        Scheduler,
        std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    ) {
        use dreamvm_atom_table::AtomTable;

        let bifs = selected_test_bif_table();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .expect("parse selected receive fixture");
        let module = dreamvm_ir::lower(&repr, &bifs).expect("lower selected receive fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let module = scheduler
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate selected receive fixture");
        (scheduler, module)
    }

    fn selected_waiting_receiver(
        scheduler: &mut Scheduler,
        module: &std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    ) -> DreamPid {
        let function = scheduler.atom_table().intern("receive_one").unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[])
            .expect("prepare selected receive entry");
        let receiver = scheduler.spawn_activated_module(
            std::sync::Arc::clone(module),
            entry,
            dreamvm_process::SpawnOpts::default(),
        );
        for _ in 0..128 {
            if scheduler
                .test_with_resident(&receiver, |process| process.status.clone())
                .is_some_and(|status| status == dreamvm_process::ProcessStatus::Waiting)
            {
                return receiver;
            }
            match scheduler.run_one() {
                dreamvm_sched::RunResult::Exited(pid, reason, _) if pid == receiver => {
                    panic!("selected receiver exited before waiting: {reason:?}")
                }
                dreamvm_sched::RunResult::Exception(pid, error) if pid == receiver => {
                    panic!("selected receiver raised before waiting: {error:?}")
                }
                _ => {}
            }
        }
        panic!("selected receiver did not wait")
    }

    fn selected_exit_message(scheduler: &mut Scheduler, receiver: &DreamPid) -> erly_etf::Term {
        let mut outcomes = Vec::new();
        for _ in 0..256 {
            let outcome = scheduler.run_one();
            if outcomes.len() < 8 {
                outcomes.push(format!("{outcome:?}"));
            }
            match outcome {
                dreamvm_sched::RunResult::Exited(
                    pid,
                    dreamvm_sched::SchedulerExitReason::Normal,
                    value,
                ) if &pid == receiver => {
                    return dreamvm_etf::owned_to_etf(value)
                        .expect("selected EXIT message projects to ETF");
                }
                dreamvm_sched::RunResult::Exited(pid, reason, _) if &pid == receiver => {
                    panic!("selected receiver exited abnormally: {reason:?}")
                }
                dreamvm_sched::RunResult::Exception(pid, error) if &pid == receiver => {
                    panic!("selected receiver raised: {error:?}")
                }
                _ => {}
            }
        }
        let state = scheduler.test_with_resident(receiver, |process| {
            (
                process.status.clone(),
                process.inbox.signal_len(),
                process.pending_signal_len(),
                process.inbox.message_len(),
                process
                    .rare_opt()
                    .map(|rare| rare.links.iter().cloned().collect::<Vec<_>>()),
            )
        });
        panic!(
            "selected receiver did not return its EXIT message: state={state:?} outcomes={outcomes:?}"
        )
    }

    fn assert_noconnection_exit(message: erly_etf::Term, source: &DreamPid) {
        let erly_etf::Term::Tuple(ref fields) = message else {
            panic!("selected link failure returned a non-tuple message")
        };
        assert_eq!(fields.len(), 3);
        assert!(matches!(&fields[0], erly_etf::Term::Atom(atom) if atom.as_str() == "EXIT"));
        assert_eq!(fields[1], erly_etf::Term::Pid(source.to_erly()));
        assert!(
            matches!(&fields[2], erly_etf::Term::Atom(atom) if atom.as_str() == "noconnection")
        );
    }

    fn activate_selected_test_identity(scheduler: &Scheduler, node: &str) {
        let token = scheduler
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .expect("reserve selected test distribution incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid selected test node name"),
            0,
        )
        .expect("reserve selected test wire identity");
        scheduler
            .vm_identity_domain()
            .activate_distribution(&token, &mut reservation)
            .expect("activate selected test distribution identity");
    }

    #[tokio::test]
    async fn stopped_unbound_spawns_settle_the_original_finite_cohort_once() {
        use crate::DistributionRuntime;
        use dreamvm_process::DistSpawnReplyState;
        use erly_etf::Term;

        let (scheduler, module) = selected_receive_scenario();
        let mut schedulers = dreamvm_sched::SchedulerSet::build(scheduler, 2).into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("stop-source@identity.test").unwrap(),
            "cookie",
            primary.arc_atom_table(),
            "127.0.0.1:9".parse().unwrap(),
            primary.vm_identity_domain().clone(),
            primary.port_id_generator(),
        )
        .unwrap();
        node.activate_identity_without_listener().unwrap();
        let peer = NodeName::parse("stop-peer@identity.test").unwrap();
        let mut expected = Vec::new();
        let mut requests = Vec::new();
        for id in 0..4 {
            let owner = if id == 3 { &mut sibling } else { &mut primary };
            let requester = selected_waiting_receiver(owner, &module);
            let request_ref = owner
                .vm_identity_domain()
                .mint_ref([910 + id, 0, 0])
                .unwrap();
            owner.test_with_resident_ops(|residents| {
                residents.record_dist_spawn_reply_state(
                    &requester,
                    request_ref.clone(),
                    DistSpawnReplyState {
                        connection_epoch: None,
                        peer_node: peer.clone(),
                        reply_tag: OwnedTerm::portable_atom(erly_symbols::Atom::known(
                            "spawn_reply",
                        )),
                        no_smsg: false,
                        no_emsg: false,
                        link: false,
                        monitor: false,
                        monitor_tag: None,
                    },
                );
            });
            expected.push((
                requester.clone(),
                Term::Tuple(vec![
                    Term::Atom(erly_symbols::Atom::known("spawn_reply")),
                    Term::Reference(request_ref.to_erly()),
                    Term::Atom(erly_symbols::Atom::known("error")),
                    Term::Atom(erly_symbols::Atom::known("noconnection")),
                ]),
            ));
            requests.push(PendingDistSpawnRequest {
                target_node: peer.clone(),
                connection_epoch: None,
                from: requester.clone(),
                group_leader: requester,
                module: erly_symbols::Atom::known("erlang"),
                function: erly_symbols::Atom::known("self"),
                arity: 0,
                args: OwnedTerm::portable_nil(),
                options: OwnedTerm::portable_nil(),
                trace_token: None,
                request_ref,
            });
        }
        let worker_request = requests.pop().unwrap();
        let primary_request = requests.pop().unwrap();
        let suffix = requests.pop().unwrap();
        let head = SelectedDistSpawnHead::new(requests.pop().unwrap());
        let lane_idx = node.lane_mut_or_insert(peer.as_atom().clone());
        node.outbound_lanes[lane_idx].head = Some(SelectedDistHead::Spawn(head));
        primary.test_with_resident_ops(|residents| residents.queue_dist_spawn_request(suffix));
        node.outbound_ingress = Some(OutboundDistIngress::new(claim_detached_outbox(
            &mut primary,
        )));
        // There is no peer whose disconnect could bail out a None-epoch reply.
        assert!(node.nodes_connected().is_empty());
        let mut runtime = DistributionRuntime::new(node, None);
        runtime.bind_dynamic_workers(&primary).unwrap();
        primary.test_with_resident_ops(|residents| {
            residents.queue_dist_spawn_request(primary_request)
        });
        let sibling_pid = expected[3].0.clone();
        sibling.test_with_resident_ops(|residents| {
            residents.queue_dist_link(dreamvm_process::PendingDistLink {
                target_node: peer.clone(),
                local: sibling_pid.clone(),
                remote: DreamPid::external(erly_symbols::Pid::new(peer.as_atom().clone(), 1, 0, 1)),
            })
        });
        runtime
            .try_enqueue_worker_op_for_test(WorkerDistOp::Outbox(claim_detached_outbox(
                &mut sibling,
            )))
            .unwrap_or_else(|_| panic!("first nonspawn batch"));
        sibling
            .test_with_resident_ops(|residents| residents.queue_dist_spawn_request(worker_request));
        runtime
            .try_enqueue_worker_op_for_test(WorkerDistOp::Outbox(claim_detached_outbox(
                &mut sibling,
            )))
            .unwrap_or_else(|_| panic!("original worker spawn"));
        sibling.test_with_resident_ops(|residents| {
            residents.queue_dist_unlink(dreamvm_process::PendingDistUnlink {
                target_node: peer.clone(),
                id: 1,
                local: sibling_pid.clone(),
                remote: DreamPid::external(erly_symbols::Pid::new(peer.as_atom().clone(), 1, 0, 1)),
            })
        });
        runtime
            .try_enqueue_worker_op_for_test(WorkerDistOp::Outbox(claim_detached_outbox(
                &mut sibling,
            )))
            .unwrap_or_else(|_| panic!("last nonspawn batch"));

        for (requester, _) in &expected {
            let owner = if sibling.test_contains_resident(requester) {
                &mut sibling
            } else {
                &mut primary
            };
            assert_eq!(
                owner.test_with_resident(requester, |process| {
                    let replies = &process.rare_opt().unwrap().dist_spawn_reply_state;
                    (
                        process.inbox.message_len(),
                        replies.len(),
                        replies
                            .values()
                            .all(|reply| reply.connection_epoch.is_none()),
                    )
                }),
                Some((0, 1, true))
            );
        }

        runtime.fail_unpublished_dist_spawns(&mut primary).unwrap();
        runtime.fail_unpublished_dist_spawns(&mut primary).unwrap();
        let Some(WorkerDistOp::Outbox(mut first)) = runtime.try_take_worker_op_for_test() else {
            panic!("the first nonspawn claim keeps its place");
        };
        assert!(matches!(first.next_signal(), Some(DistSignal::Link(_))));
        assert!(first.is_empty());
        let Some(WorkerDistOp::Outbox(mut last)) = runtime.try_take_worker_op_for_test() else {
            panic!("the last nonspawn claim keeps its place");
        };
        assert!(matches!(last.next_signal(), Some(DistSignal::Unlink(_))));
        assert!(last.is_empty());
        assert!(runtime.try_take_worker_op_for_test().is_none());
        assert!(primary.dist_outbox().take_spawn_requests().is_empty());
        assert!(!runtime.node().selected_dist_outbound_pending());
        // Reset services one ingress frontier, not the complete reply cohort.
        // Unsettled original reply state and ingress survive it and must reach
        // the actual BEAM receive as ordinary scheduler progress resumes.
        primary.reset_distribution_incarnation();
        sibling.reset_distribution_incarnation();
        let mut observed = Vec::new();
        for _ in 0..256 {
            for owner in [&mut primary, &mut sibling] {
                match owner.run_one() {
                    dreamvm_sched::RunResult::Exited(
                        pid,
                        dreamvm_sched::SchedulerExitReason::Normal,
                        value,
                    ) => {
                        assert!(!observed.iter().any(|(original, _)| original == &pid));
                        observed.push((pid, dreamvm_etf::owned_to_etf(value).unwrap()));
                    }
                    dreamvm_sched::RunResult::Exception(pid, failure) => {
                        panic!("original requester {pid:?}: {failure:?}")
                    }
                    _ => {}
                }
            }
            if observed.len() == expected.len() {
                break;
            }
        }
        assert_eq!(observed.len(), expected.len());
        assert!(expected.iter().all(|entry| observed.contains(entry)));
    }

    #[tokio::test]
    async fn selected_native_fiber_send_failure_and_cancellation_conserve_original_ack() {
        use dreamvm_fiber::{
            DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion,
        };
        use dreamvm_sched::fiber::spawn_fiber;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn sender(
            scheduler: &mut Scheduler,
            target: DreamPid,
            completed: Arc<AtomicUsize>,
        ) -> DreamPid {
            let fiber = FiberFuture::from_body(
                FiberBuild {
                    label: "selected-dist-ack".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                move |fiber| {
                    assert!(
                        fiber.send(target, 17u64).is_err(),
                        "a disconnected original send must reject"
                    );
                    completed.fetch_add(1, Ordering::Relaxed);
                    let _ = fiber.recv::<u64>();
                    selected_normal_completion()
                },
            )
            .expect("the original fiber allocates");
            spawn_fiber(scheduler, fiber)
        }

        fn wait_for_original_send(scheduler: &mut Scheduler) {
            for _ in 0..200 {
                if !scheduler.pending_dist_sends().is_empty() {
                    return;
                }
                let _ = scheduler.run_one();
            }
            panic!("the real fiber must publish its original send");
        }

        fn take_original_send(scheduler: &mut Scheduler) -> DetachedDistOutboxClaim {
            wait_for_original_send(scheduler);
            claim_detached_outbox(scheduler)
        }

        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("selected-dist-ack@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
            "127.0.0.1:9".parse().unwrap(),
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .expect("construct the disconnected exact-VM node");
        node.activate_identity_without_listener()
            .expect("the coordinator owns the VM's distribution identity");
        let target = DreamPid::external(erly_symbols::Pid::new(
            "missing-ack-peer@identity.test".parse().unwrap(),
            7,
            0,
            1,
        ));
        let completed = Arc::new(AtomicUsize::new(0));
        let first = sender(&mut scheduler, target.clone(), completed.clone());
        let batch = take_original_send(&mut scheduler);
        assert_eq!(
            completed.load(Ordering::Relaxed),
            0,
            "outbox insertion cannot acknowledge the send"
        );
        node.install_outbound_claim(batch);
        drive_head_once(&mut node, &mut scheduler).await;
        assert!(matches!(
            send_head(&node).and_then(|head| head.stage.as_ref()),
            Some(SelectedDistSendStage::TerminalReceipt { admitted: false })
        ));
        assert_eq!(
            completed.load(Ordering::Relaxed),
            0,
            "failure retains the original ACK until publication"
        );
        drive_head_once(&mut node, &mut scheduler).await;
        assert!(send_head(&node).is_none());
        for _ in 0..100 {
            let _ = scheduler.run_one();
        }
        assert_eq!(
            completed.load(Ordering::Relaxed),
            1,
            "the original failure resumes once"
        );
        assert!(
            scheduler
                .test_with_resident(&first, |process| matches!(
                    process.fiber_park(),
                    Some(dreamvm_process::FiberPark::RecvAny { .. })
                ))
                .unwrap()
        );

        let cancelled_count = Arc::new(AtomicUsize::new(0));
        let cancelled = sender(&mut scheduler, target, cancelled_count.clone());
        let batch = take_original_send(&mut scheduler);
        node.install_outbound_claim(batch);
        scheduler.terminate_process(&cancelled, dreamvm_process::ExitReason::Kill);
        for _ in 0..100 {
            let _ = scheduler.run_one();
            if scheduler.test_resident_generation(&cancelled).is_none() {
                break;
            }
        }
        assert!(
            scheduler.test_resident_generation(&cancelled).is_none(),
            "actual terminal cleanup removes the original caller"
        );
        drive_head_once(&mut node, &mut scheduler).await;
        assert!(
            send_head(&node).is_none(),
            "cancelled source and receipt retire without admission"
        );
        for _ in 0..100 {
            let _ = scheduler.run_one();
        }
        assert_eq!(
            cancelled_count.load(Ordering::Relaxed),
            0,
            "a cancelled original continuation cannot consume an ACK"
        );
        assert_eq!(
            completed.load(Ordering::Relaxed),
            1,
            "later cancellation leaves the earlier resident unchanged"
        );

        // Use the same real native sender and transport boundary to prove that
        // a cold send binds once, then cannot migrate to a replacement socket.
        use erly_erldist_tokio::{
            AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
        };
        let peer = NodeName::parse("selected-cid-peer@127.0.0.1").unwrap();
        let identity =
            HandshakeIdentity::new(peer.clone(), 1, HandshakeRole::Acceptor, DFlags::default());
        let mut listener = bind_without_epmd(
            &identity,
            "cookie",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .unwrap();
        node = node.with_erl_dist_port(Some(listener.local_addr().port()));
        let remote = DreamPid::external(erly_symbols::Pid::new(peer.as_atom().clone(), 9, 0, 1));
        let accepted = Arc::new(AtomicUsize::new(0));
        let acknowledged = accepted.clone();
        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "selected-dist-cid".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                fiber.send(remote, vec![17u64; 256]).unwrap();
                acknowledged.fetch_add(1, Ordering::Relaxed);
                let _ = fiber.recv::<u64>();
                selected_normal_completion()
            },
        )
        .unwrap();
        let _sender = spawn_fiber(&mut scheduler, fiber);
        wait_for_original_send(&mut scheduler);
        assert_eq!(
            scheduler.pending_dist_sends()[0].original_connection_id(),
            None
        );
        let batch = claim_detached_outbox(&mut scheduler);
        let (first_socket, connected) = tokio::join!(listener.accept(), node.connect(&peer));
        let first_socket = first_socket.unwrap();
        connected.unwrap();
        let original = node
            .identity_domain()
            .connected_node_entry(peer.as_atom())
            .unwrap()
            .connection_id;
        node.install_outbound_claim(batch);
        drive_head_once(&mut node, &mut scheduler).await;
        drive_head_once(&mut node, &mut scheduler).await;
        let head = send_head(&node).unwrap();
        assert_eq!(head.original_connection_id, Some(u64::from(original)));
        assert!(
            matches!(
                head.stage,
                Some(SelectedDistSendStage::EncodingMessage { .. })
            ),
            "the original large list must retain an encoding continuation"
        );
        assert_eq!(accepted.load(Ordering::Relaxed), 0);

        let (replacement_socket, connected) = tokio::join!(listener.accept(), node.connect(&peer));
        let replacement_socket = replacement_socket.unwrap();
        connected.unwrap();
        assert_ne!(
            node.identity_domain()
                .connected_node_entry(peer.as_atom())
                .unwrap()
                .connection_id,
            original,
        );
        drive_head_once(&mut node, &mut scheduler).await;
        assert!(send_head(&node).is_none());
        assert_eq!(node.dist_peer_queue_size(&peer), Some(0));
        for _ in 0..100 {
            let _ = scheduler.run_one();
        }
        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        drive_head_once(&mut node, &mut scheduler).await;
        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        // Retain a genuinely installed frame, then seal through the original
        // halt authority. Terminal retirement must not treat it as unpublished
        // or resume its native continuation after the final halt.
        let terminal_count = Arc::new(AtomicUsize::new(0));
        let terminal_sender = |scheduler: &mut Scheduler, items: usize| {
            let terminal_observed = terminal_count.clone();
            let terminal_target =
                DreamPid::external(erly_symbols::Pid::new(peer.as_atom().clone(), 10, 0, 1));
            let terminal_fiber = FiberFuture::from_body(
                FiberBuild {
                    label: "selected-dist-terminal".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                move |fiber| {
                    fiber.send(terminal_target, vec![23u64; items]).unwrap();
                    terminal_observed.fetch_add(1, Ordering::Relaxed);
                    selected_normal_completion()
                },
            )
            .unwrap();
            spawn_fiber(scheduler, terminal_fiber);
        };
        terminal_sender(&mut scheduler, 1);
        let terminal_batch = take_original_send(&mut scheduler);
        terminal_sender(&mut scheduler, 256);
        for _ in 0..200 {
            if !scheduler.pending_dist_sends().is_empty() {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert_eq!(
            scheduler.pending_dist_sends().len(),
            1,
            "the primary retains its original unpublished source"
        );
        node.install_outbound_claim(terminal_batch);
        for _ in 0..200 {
            drive_head_once(&mut node, &mut scheduler).await;
            if matches!(
                send_head(&node).and_then(|head| head.stage.as_ref()),
                Some(SelectedDistSendStage::Installed { .. })
            ) {
                break;
            }
        }
        let terminal_stage = send_head(&node)
            .and_then(|head| head.stage.as_ref())
            .map(|stage| match stage {
                SelectedDistSendStage::Initial { .. } => "initial",
                SelectedDistSendStage::EncodingMessage { .. } => "encoding-message",
                SelectedDistSendStage::EncodingTokenLabel { .. } => "encoding-token",
                SelectedDistSendStage::Encoded { .. } => "encoded",
                SelectedDistSendStage::FrameSource { .. } => "frame-source",
                SelectedDistSendStage::Prepared { .. } => "prepared",
                SelectedDistSendStage::TerminalReceipt { .. } => "terminal-receipt",
                SelectedDistSendStage::Installed { .. } => "installed",
            });
        assert!(
            matches!(
                send_head(&node).and_then(|head| head.stage.as_ref()),
                Some(SelectedDistSendStage::Installed { .. })
            ),
            "the real frame must be admitted before terminal retirement: stage={terminal_stage:?}"
        );
        assert_eq!(terminal_count.load(Ordering::Relaxed), 0);
        assert!(scheduler.request_global_halt(0, dreamvm_sched::HaltKind::Immediate));
        assert!(node.retire_selected_dist_terminal(&mut scheduler));
        assert!(retire_terminal_primary_outbox(&mut node, &mut scheduler));
        assert!(scheduler.pending_dist_sends().is_empty());
        assert!(!node.selected_dist_outbound_pending());
        for _ in 0..10 {
            let _ = scheduler.run_one();
        }
        assert_eq!(
            terminal_count.load(Ordering::Relaxed),
            0,
            "final halt cannot execute the accepted sender continuation"
        );
        assert!(
            node.retire_selected_dist_terminal(&mut scheduler),
            "terminal retirement is once-only"
        );
        drop((first_socket, replacement_socket));
    }

    #[test]
    fn selected_wire_target_preserves_priority_for_pid_and_registered_name() {
        let remote_node = erly_symbols::Atom::known("peer@host");
        let remote_pid = DreamPid::external(erly_symbols::Pid::new(remote_node.clone(), 7, 0, 1));
        let (_, wire_pid) = selected_dist_wire_target(&dreamvm_process::DistSendTarget::Pid {
            pid: remote_pid.clone(),
            priority: true,
        })
        .expect("a remote pid names one peer");
        assert!(matches!(
            wire_pid,
            PreparedDistSendTarget::Pid {
                pid,
                priority: true,
            } if pid == remote_pid.to_erly()
        ));

        let name = dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("server"), 1, 0);
        let node = dreamvm_term::AtomIndex::pack(remote_node.clone(), 2, 0);
        let (peer, wire_name) =
            selected_dist_wire_target(&dreamvm_process::DistSendTarget::RegName {
                name: name.clone(),
                node,
                priority: true,
            })
            .expect("a remote registered name names one peer");
        assert_eq!(peer.as_str(), remote_node.as_str());
        assert!(matches!(
            wire_name,
            PreparedDistSendTarget::RegName {
                name: wire_name,
                priority: true,
            } if wire_name == name.atom().clone()
        ));
    }

    #[tokio::test]
    async fn selected_failed_remote_link_queues_one_noconnection_exit() {
        use dreamvm_process::PendingDistLink;

        let (mut scheduler, module) = selected_receive_scenario();
        activate_selected_test_identity(&scheduler, "selected-driver-link@identity.test");
        let linker = selected_waiting_receiver(&mut scheduler, &module);
        let remote = DreamPid::external(erly_symbols::Pid::new(
            "peer@host".parse().unwrap(),
            9,
            0,
            1,
        ));
        scheduler
            .test_with_resident_mut_rescheduled(&linker, |process| {
                process.flags.trap_exit = true;
                process.rare_mut().links.insert(remote.clone());
            })
            .unwrap();
        let pending = PendingDistLink {
            target_node: NodeName::parse("peer@host").unwrap(),
            local: linker.clone(),
            remote: remote.clone(),
        };

        let mut node = DreamNode::start(
            NodeName::parse("selected-driver-link@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
        )
        .expect("construct disconnected selected node");
        flush_dist_link(&mut node, pending, &mut scheduler).await;
        assert_noconnection_exit(selected_exit_message(&mut scheduler, &linker), &remote);
    }

    #[tokio::test]
    async fn selected_spawn_link_bind_cannot_cross_connection_replacement() {
        use erly_erldist_tokio::{
            AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
        };
        let (mut scheduler, module) = selected_receive_scenario();
        let requester = selected_waiting_receiver(&mut scheduler, &module);
        let peer = NodeName::parse("spawn-epoch-peer@127.0.0.1").unwrap();
        let child = DreamPid::external(erly_symbols::Pid::new(peer.as_atom().clone(), 90, 0, 1));
        scheduler
            .test_with_resident_mut_rescheduled(&requester, |process| {
                process.flags.trap_exit = true;
                process.rare_mut().links.insert(child.clone());
            })
            .unwrap();
        let identity =
            HandshakeIdentity::new(peer.clone(), 1, HandshakeRole::Acceptor, DFlags::default());
        let mut listener = bind_without_epmd(
            &identity,
            "cookie",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .unwrap();
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("selected-spawn@127.0.0.1").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
            "127.0.0.1:9".parse().unwrap(),
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .unwrap()
        .with_erl_dist_port(Some(listener.local_addr().port()));
        node.activate_identity_without_listener()
            .expect("the coordinator owns the VM's distribution identity");
        let (first, connected) = tokio::join!(listener.accept(), node.connect(&peer));
        let first = first.unwrap();
        connected.unwrap();
        let original_epoch = node.selected_dist_spawn_connection_epoch(&peer).unwrap();
        let (replacement, connected) = tokio::join!(listener.accept(), node.connect(&peer));
        let replacement = replacement.unwrap();
        connected.unwrap();
        let replacement_epoch = node.selected_dist_spawn_connection_epoch(&peer).unwrap();
        assert_ne!(original_epoch, replacement_epoch);
        flush_dist_spawn_link(
            &mut node,
            DetachedDistSpawnLink {
                connection_epoch: Some(original_epoch),
                peer_node: peer.clone(),
                requester: requester.clone(),
                child: child.clone(),
                outcome: DetachedDistSpawnLinkOutcome::Bind,
            },
            &mut scheduler,
        )
        .await;
        assert_noconnection_exit(selected_exit_message(&mut scheduler, &requester), &child);
        assert_eq!(
            node.selected_dist_spawn_connection_epoch(&peer),
            Some(replacement_epoch)
        );
        assert_eq!(node.dist_peer_queue_size(&peer), Some(0));
        drop((first, replacement));
    }

    #[tokio::test]
    async fn selected_spawn_link_bind_after_disconnect_queues_one_exit() {
        use dreamvm_process::{DistSpawnLinkOutcome, PendingDistSpawnLink};

        let (mut scheduler, module) = selected_receive_scenario();
        let requester = selected_waiting_receiver(&mut scheduler, &module);
        let child = DreamPid::external(erly_symbols::Pid::new(
            "peer@host".parse().unwrap(),
            90,
            0,
            0,
        ));
        scheduler
            .test_with_resident_mut_rescheduled(&requester, |process| {
                process.flags.trap_exit = true;
                process.rare_mut().links.insert(child.clone());
            })
            .unwrap();
        scheduler.test_queue_dist_spawn_link(PendingDistSpawnLink {
            connection_epoch: None,
            peer_node: NodeName::parse("peer@host").unwrap(),
            requester: requester.clone(),
            child: child.clone(),
            outcome: DistSpawnLinkOutcome::Bind,
        });
        let mut node = DreamNode::start(
            NodeName::parse("selected-dream@host").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
        )
        .expect("construct disconnected selected node");

        node.install_outbound_claim(claim_detached_outbox(&mut scheduler));
        node.advance_outbound_controls(&mut scheduler).await;
        assert_noconnection_exit(selected_exit_message(&mut scheduler, &requester), &child);
    }
}
