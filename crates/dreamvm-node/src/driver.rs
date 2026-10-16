//! Scheduler-facing distribution drive step.
//!
//! The scheduler owns process state and parks outbound distribution work on
//! typed queues. `DreamNode` owns peer connections. This module is the single
//! bridge between those owners: each drive step drains scheduler work in signal
//! order, polls peers into the scheduler inbox, and publishes node state back to
//! BEAM-facing registries.

use std::future::Future;
use std::time::Duration;

use dreamvm_distribution::term_conv::{
    SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession,
};

use dreamvm_process::{
    OffVmRemoteAction, PendingDistDemonitor, PendingDistExit, PendingDistLink, PendingDistLinkExit,
    PendingDistLinkExitDrain, PendingDistMonitor, PendingDistRelationshipNoproc,
    PendingDistSpawnLink, PendingDistSpawnMonitor, PendingDistSpawnReply, PendingDistSpawnRequest,
    PendingDistUnlink,
};
use dreamvm_resources::{DistEvent, DistInboxSender, DistMonitorObject, DistMonitorRecipient};

use dreamvm_resources::{OwnedBatchDrain, SelectedEtfExitEnvelope, SelectedEtfExitReason};
use dreamvm_sched::{NoprocReply, RunResult, Scheduler};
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
                let has_runnable_work = has_outbound_work || scheduler.has_runnable_work();
                let has_pollable_traps = scheduler.has_pollable_traps();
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
    sender: DreamPid,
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
    EncodingOptions {
        identity: SelectedDistSpawnWireIdentity,
        term_budget: usize,
        arguments: OwnedTerm,
        session: SelectedOwnedEtfEncodeSession,
    },
    EncodingArguments {
        identity: SelectedDistSpawnWireIdentity,
        options: SelectedEncodedOwnedSource,
        session: SelectedOwnedEtfEncodeSession,
    },
    Encoded {
        identity: SelectedDistSpawnWireIdentity,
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
}

/// Remaining selected spawn requests retained behind the sole active head.
pub(crate) struct SelectedDistSpawnIngress {
    pending: std::vec::IntoIter<PendingDistSpawnRequest>,
}

impl SelectedDistSpawnIngress {
    fn new(pending: Vec<PendingDistSpawnRequest>) -> Self {
        Self {
            pending: pending.into_iter(),
        }
    }

    fn as_slice(&self) -> &[PendingDistSpawnRequest] {
        self.pending.as_slice()
    }
}

impl Iterator for SelectedDistSpawnIngress {
    type Item = PendingDistSpawnRequest;

    fn next(&mut self) -> Option<Self::Item> {
        self.pending.next()
    }
}

impl Drop for SelectedDistSpawnIngress {
    fn drop(&mut self) {
        for request in self.pending.by_ref() {
            retire_selected_dist_spawn_request(request);
        }
    }
}

enum SelectedDistSpawnReplyStage {
    Source(PendingDistSpawnReply),
    FrameSource {
        entry: PendingDistSpawnReply,
        reply: PreparedDistSpawnReply,
    },
    Prepared {
        entry: PendingDistSpawnReply,
        frame: PreparedDistFrame,
    },
    Installed {
        peer: NodeName,
    },
}

/// Sole selected spawn-reply FIFO head.
pub(crate) struct SelectedDistSpawnReplyHead {
    stage: Option<SelectedDistSpawnReplyStage>,
}

/// Durable suffix behind the sole selected spawn-reply head.
pub(crate) struct SelectedDistSpawnReplyIngress {
    pending: OwnedBatchDrain<PendingDistSpawnReply>,
}

impl SelectedDistSpawnReplyIngress {
    fn new(pending: OwnedBatchDrain<PendingDistSpawnReply>) -> Self {
        Self { pending }
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

impl Iterator for SelectedDistSpawnReplyIngress {
    type Item = PendingDistSpawnReply;

    fn next(&mut self) -> Option<Self::Item> {
        self.pending.next()
    }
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
                                    drop(frame);
                                    self.token_generation = None;
                                    SelectedDistSendStage::Initial {
                                        message: retained.into_untraced_message(),
                                        token: None,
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
        } = request;
        Self {
            connection_epoch,
            requester: from.clone(),
            request_ref: request_ref.clone(),
            binding: None,
            stage: Some(SelectedDistSpawnStage::Initial {
                identity: SelectedDistSpawnWireIdentity {
                    peer: target_node,
                    request_id: request_ref.to_erly(),
                    from: from.to_erly(),
                    group_leader: group_leader.to_erly(),
                    module,
                    function,
                    arity,
                },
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
                SelectedDistSpawnStage::EncodingOptions {
                    identity,
                    term_budget,
                    arguments,
                    session: SelectedOwnedEtfEncodeSession::new_with_wire_limit(
                        options,
                        term_budget,
                    ),
                }
            }
            SelectedDistSpawnStage::EncodingOptions {
                identity,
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
                        return self.fail_noconnection(scheduler);
                    }
                    SelectedDistSpawnStage::EncodingOptions {
                        identity,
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
                        return self.fail_noconnection(scheduler);
                    };
                    SelectedDistSpawnStage::EncodingArguments {
                        identity,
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
                    return self.fail_noconnection(scheduler);
                }
            },
            SelectedDistSpawnStage::EncodingArguments {
                identity,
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
                        return self.fail_noconnection(scheduler);
                    }
                    SelectedDistSpawnStage::EncodingArguments {
                        identity,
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
                    return self.fail_noconnection(scheduler);
                }
            },
            SelectedDistSpawnStage::Encoded {
                identity,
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
                SelectedDistSpawnStage::FrameSource {
                    peer,
                    request,
                    retained: SelectedDistSpawnRetainedSources {
                        options: option_source,
                        arguments: argument_source,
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
                    || retained.publish_one_magic_reference(),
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
                            }) => SelectedDistSpawnStage::Prepared {
                                peer,
                                frame,
                                retained,
                            },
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
        let Some(stage) = self.stage.take() else {
            return;
        };
        match stage {
            SelectedDistSpawnStage::Initial {
                options, arguments, ..
            } => retire_selected_dist_spawn_initial(options, arguments),
            SelectedDistSpawnStage::EncodingOptions {
                arguments, session, ..
            } => retire_selected_dist_spawn_initial(session.into_source(), arguments),
            SelectedDistSpawnStage::EncodingArguments {
                options, session, ..
            } => {
                retire_selected_dist_encoded(options);
                retire_selected_owned(session.into_source());
            }
            SelectedDistSpawnStage::Encoded {
                options, arguments, ..
            } => {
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
    fn new(entry: PendingDistSpawnReply) -> Self {
        Self {
            stage: Some(SelectedDistSpawnReplyStage::Source(entry)),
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
                SelectedDistSpawnReplyStage::FrameSource { entry, reply }
            }
            SelectedDistSpawnReplyStage::FrameSource { entry, reply } => {
                match node.prepare_selected_dist_spawn_reply(&entry.peer_node, reply) {
                    Ok(frame) => SelectedDistSpawnReplyStage::Prepared { entry, frame },
                    Err(crate::node::SelectedNodePreparedSpawnReplyFailure::NoConnection {
                        reply,
                        ..
                    }) => {
                        drop(reply);
                        publish_selected_spawn_reply_lost(entry, scheduler);
                        return SelectedDistSpawnReplyDrive::Complete;
                    }
                    Err(crate::node::SelectedNodePreparedSpawnReplyFailure::Frame(error)) => {
                        let (kind, reply) = error.into_parts();
                        if kind == PreparedDistSpawnReplyFailureKind::Allocation {
                            SelectedDistSpawnReplyStage::FrameSource { entry, reply }
                        } else {
                            drop(reply);
                            publish_selected_spawn_reply_lost(entry, scheduler);
                            return SelectedDistSpawnReplyDrive::Complete;
                        }
                    }
                }
            }
            SelectedDistSpawnReplyStage::Prepared { entry, frame } => {
                let peer = entry.peer_node.clone();
                let requester = entry.to.to_erly();
                let request_ref = entry.request_id.to_erly();
                let commit = node.commit_selected_dist_spawn_reply(
                    &peer,
                    frame,
                    entry.result.as_ref(),
                    &requester,
                    &request_ref,
                    entry.link_setup,
                    entry.monitor_setup,
                    || Ok::<(), core::convert::Infallible>(()),
                );
                match commit {
                    Ok(()) => {
                        SelectedDistSpawnReplyStage::Installed { peer }
                    },
                    Err(crate::node::SelectedNodePreparedSpawnReplyCommitFailure::NoConnection {
                        frame,
                        ..
                    }) => {
                        drop(frame);
                        publish_selected_spawn_reply_lost(entry, scheduler);
                        return SelectedDistSpawnReplyDrive::Complete;
                    }
                    Err(crate::node::SelectedNodePreparedSpawnReplyCommitFailure::Peer(
                        dreamvm_distribution::SelectedPreparedSpawnReplyCommitFailure::RelationshipStorage {
                            frame,
                        },
                    )) => SelectedDistSpawnReplyStage::Prepared { entry, frame },
                    Err(crate::node::SelectedNodePreparedSpawnReplyCommitFailure::Peer(
                        dreamvm_distribution::SelectedPreparedSpawnReplyCommitFailure::Send(
                            failure,
                        ),
                    )) => {
                        use dreamvm_distribution::SelectedPreparedSendCommitFailure as Failure;
                        match failure {
                            Failure::BackpressureStorage { frame } => {
                                SelectedDistSpawnReplyStage::Prepared { entry, frame }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Admission(error)) => {
                                let (kind, frame) = error.into_parts();
                                if matches!(
                                    kind,
                                    PreparedFrameAdmissionFailureKind::QueueBusy { .. }
                                ) {
                                    SelectedDistSpawnReplyStage::Prepared { entry, frame }
                                } else {
                                    drop(frame);
                                    publish_selected_spawn_reply_lost(entry, scheduler);
                                    return SelectedDistSpawnReplyDrive::Complete;
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error,
                                ..
                            }) => match error {},
                            Failure::Routability { frame, .. } => {
                                drop(frame);
                                publish_selected_spawn_reply_lost(entry, scheduler);
                                return SelectedDistSpawnReplyDrive::Complete;
                            }
                            Failure::Installed(error) => {
                                let inbox = scheduler.dist_inbox_sender();
                                quarantine_uncertain_connection(node, &peer, &inbox);
                                tracing::trace!(
                                    target: "dreamvm_distribution::dist_spawn_reply",
                                    %error,
                                    "selected spawn reply installed before transport failure; peer retired",
                                );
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

fn publish_selected_spawn_reply_lost(entry: PendingDistSpawnReply, scheduler: &mut Scheduler) {
    let PendingDistSpawnReply {
        peer_node: _,
        to,
        request_id,
        result,
        error_reason,
        link_setup,
        monitor_setup,
    } = entry;
    drop(error_reason);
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
    fn into_untraced_message(self) -> OwnedTerm {
        let Self {
            message,
            token_label,
            message_saves,
            token_saves,
            retirement_incident,
        } = self;
        drop((message_saves, token_saves));
        let label_incident = token_label.is_some_and(retire_selected_owned);
        if retirement_incident || label_incident {
            tracing::error!(target: "dreamvm_distribution::dist_send", "contained stale distribution token retirement incident");
        }
        message
    }

    fn publish_one_magic_reference(&mut self) -> Result<(), SelectedDistPublicationFailure> {
        match publish_one_deferred(
            &mut self.message_saves,
            &mut self.token_saves,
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
    fn publish_one_magic_reference(&mut self) -> Result<(), SelectedDistPublicationFailure> {
        match publish_one_deferred(
            &mut self.option_saves,
            &mut self.argument_saves,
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
        let option_incident = retire_selected_owned(self.options);
        let argument_incident = retire_selected_owned(self.arguments);
        if self.retirement_incident || option_incident || argument_incident {
            tracing::error!(
                target: "dreamvm_distribution::dist_spawn_request",
                "contained selected distribution spawn source retirement incident",
            );
        }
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
    } = request;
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
            NodeName::parse(pid.node_atom().as_str()).ok()?,
            PreparedDistSendTarget::Pid {
                pid: pid.to_erly(),
                priority: *priority,
            },
        )),
        dreamvm_process::DistSendTarget::AliasRef { alias, priority } => Some((
            NodeName::parse(alias.node_atom().as_str()).ok()?,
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
            NodeName::parse(node.atom().as_str()).ok()?,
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
    let sender = token.sender.to_erly();
    let Some(prefix_len) = 2usize.checked_add(selected_dist_i64_wire_len(token.flags)) else {
        return Err(token);
    };
    let Some(suffix_len) = selected_dist_i64_wire_len(token.serial)
        .checked_add(selected_dist_pid_wire_len(&sender).unwrap_or(usize::MAX))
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
    if write_selected_dist_pid(&sender, &mut suffix).is_none() {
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

/// One scheduler's outbound distribution sends, claimed off its distribution
/// outbox and detached from the scheduler.
///
/// Produced by [`PendingDistSendBatch::take_from`] and consumed by
/// [`DreamNode::flush_dist_send_batch`]. Opaque: the routing decision belongs
/// to the node, not to whoever claimed the batch.
///
/// The two halves are separate so a caller can claim under whatever lock
/// guards its scheduler and release it before awaiting the transport. That is
/// the same split the multi-worker runtime makes when a sibling scheduler
/// publishes its sends to the peer-pool owner.
pub struct PendingDistSendBatch {
    sends: Vec<DetachedOwnedDistSend>,
    atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
}

impl PendingDistSendBatch {
    /// Claim everything `bif_send` / `apply_host_send` has parked on this
    /// scheduler's `pending_dist_sends` queue.
    ///
    /// Claiming empties the queue, so a claimed batch that is never flushed is
    /// a batch of dropped sends.
    pub fn take_from(scheduler: &mut Scheduler) -> Self {
        let atom_table = scheduler.arc_atom_table();

        let sends = detach_owned_dist_sends(scheduler.dist_outbox().take_sends());
        Self { sends, atom_table }
    }

    /// Whether the claim found nothing to send.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sends.is_empty()
    }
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
/// The variants follow the same ordering as [`DreamNode::drive_scheduler_once`]:
/// link and monitor setup precede ordinary sends, relationship teardown follows
/// them, and link-death fanout precedes unlink. Keeping the operations on one
/// FIFO prevents separate worker channels from reordering a same-cycle
/// link/send/exit/unlink sequence at the coordinator. Scheduler-local monitor
/// setup failures use the same FIFO so their wire replies are not stranded on
/// a sibling worker.
pub(crate) enum WorkerDistOp {
    Links(Vec<PendingDistLink>),
    Monitors(Vec<PendingDistMonitor>),

    Sends(Vec<DetachedOwnedDistSend>),
    Demonitors(Vec<PendingDistDemonitor>),

    GroupLeaders(Vec<dreamvm_process::PendingDistGroupLeader>),
    Exits(Vec<PendingDistExit>),
    SpawnRequests(Vec<PendingDistSpawnRequest>),

    SpawnReplies(OwnedBatchDrain<PendingDistSpawnReply>),
    SpawnLinks(Vec<DetachedDistSpawnLink>),
    SpawnMonitors(Vec<PendingDistSpawnMonitor>),
    RelationshipNoprocs(Vec<PendingDistRelationshipNoproc>),
    LinkExits(PendingDistLinkExitDrain),
    Unlinks(Vec<PendingDistUnlink>),
    NoprocReplies(Vec<NoprocReply>),
}

/// Retire a terminal worker batch without encoding, dialing or admitting terms.
/// Sends move into the same original ingress so refused receipts retain its suffix.
pub(crate) fn retire_terminal_worker_op(node: &mut DreamNode, op: WorkerDistOp) {
    match op {
        WorkerDistOp::Sends(batch) => {
            assert!(!node.selected_dist_outbound_pending());
            node.selected_dist_send_ingress = Some(batch.into_iter());
        }
        WorkerDistOp::SpawnRequests(batch) => {
            for request in batch {
                retire_selected_dist_spawn_request(request);
            }
        }
        WorkerDistOp::Exits(batch) => {
            for entry in batch {
                retire_terminal_exit(entry.reason, entry.trace_token);
            }
        }
        WorkerDistOp::LinkExits(batch) => retire_terminal_link_exits(batch),
        WorkerDistOp::SpawnLinks(batch) => {
            for entry in batch {
                if let DetachedDistSpawnLinkOutcome::Exit(reason) = entry.outcome {
                    retire_selected_owned(reason);
                }
            }
        }
        WorkerDistOp::Links(batch) => drop(batch),
        WorkerDistOp::Monitors(batch) => drop(batch),
        WorkerDistOp::Demonitors(batch) => drop(batch),
        WorkerDistOp::GroupLeaders(batch) => drop(batch),
        WorkerDistOp::SpawnReplies(batch) => drop(batch),
        WorkerDistOp::SpawnMonitors(batch) => drop(batch),
        WorkerDistOp::RelationshipNoprocs(batch) => drop(batch),
        WorkerDistOp::Unlinks(batch) => drop(batch),
        WorkerDistOp::NoprocReplies(batch) => drop(batch),
    }
}

/// Retire the primary's original outbox after the worker FIFO prefix.
pub(crate) fn retire_terminal_primary_outbox(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
) -> bool {
    if !node.retire_selected_dist_terminal(scheduler) {
        return false;
    }
    retire_terminal_worker_op(
        node,
        WorkerDistOp::Links(scheduler.dist_outbox().take_links()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::Monitors(scheduler.dist_outbox().take_monitors()),
    );
    let sends = scheduler.dist_outbox().take_sends();
    if !sends.is_empty() {
        node.selected_dist_send_ingress = Some(detach_owned_dist_sends(sends).into_iter());
        if !node.retire_selected_dist_terminal(scheduler) {
            return false;
        }
    }
    retire_terminal_worker_op(
        node,
        WorkerDistOp::Demonitors(scheduler.dist_outbox().take_demonitors()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::GroupLeaders(scheduler.dist_outbox().take_group_leaders()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::SpawnRequests(scheduler.dist_outbox().take_spawn_requests()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::SpawnReplies(scheduler.dist_outbox().take_spawn_replies()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::Exits(scheduler.dist_outbox().take_exits()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::SpawnLinks(detach_dist_spawn_links(
            scheduler.dist_outbox().take_spawn_links(),
        )),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::SpawnMonitors(scheduler.dist_outbox().take_spawn_monitors()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::RelationshipNoprocs(scheduler.dist_outbox().take_relationship_noprocs()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::LinkExits(scheduler.dist_outbox().take_link_exits()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::Unlinks(scheduler.dist_outbox().take_unlinks()),
    );
    retire_terminal_worker_op(
        node,
        WorkerDistOp::NoprocReplies(scheduler.take_pending_dist_replies()),
    );
    true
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

pub(crate) fn retire_terminal_link_exits(batch: PendingDistLinkExitDrain) {
    for entry in batch {
        retire_terminal_exit(entry.reason, entry.trace_token);
    }
}

pub(crate) fn detach_dist_spawn_links(
    pending: Vec<PendingDistSpawnLink>,
) -> Vec<DetachedDistSpawnLink> {
    pending
        .into_iter()
        .map(|entry| DetachedDistSpawnLink {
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
        })
        .collect()
}

pub(crate) fn detach_owned_dist_sends(
    pending: Vec<dreamvm_process::PendingOwnedDistSend>,
) -> Vec<DetachedOwnedDistSend> {
    pending
        .into_iter()
        .map(|send| {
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
        })
        .collect()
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
    /// This drains BEAM-triggered connects and outbound signals in wire-order,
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

    /// Install one selected batch into the durable distribution FIFO.
    ///
    /// Installation occurs before this method returns. The ready future keeps
    /// the common caller shape without retaining the batch across a yield.
    pub fn flush_dist_send_batch(&mut self, batch: PendingDistSendBatch) -> std::future::Ready<()> {
        flush_dist_sends(self, batch.sends, &batch.atom_table)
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

        let admit_new_outbound = !self.selected_dist_outbound_pending();

        if admit_new_outbound {
            // Ask for the connections this cycle's parked sends need before
            // the dial drain runs, so a send to a cold node rides the link it
            // just brought up instead of waiting a cycle for it.
            request_autoconnect_for_pending_dist_sends(self, scheduler);
            drain_beam_connect_requests(self, scheduler).await;

            // A link must reach the wire before a same-batch send or RPC reply.
            // A spawn reply must install its link/monitor state before a
            // same-batch child exit is propagated.
            flush_pending_dist_links(self, scheduler).await;
            flush_pending_off_vm_remote_channel_monitors(self, scheduler).await;
            flush_pending_dist_monitors(self, scheduler).await;
            flush_pending_dist_sends(self, scheduler).await;

            if !self.selected_dist_outbound_pending() {
                let pending = scheduler.dist_outbox().take_group_leaders();
                flush_dist_group_leaders(self, pending, scheduler).await;
            }
        }

        if self.selected_dist_send_pending() {
            self.drive_selected_dist_send_once(scheduler);
        } else if self.selected_dist_group_leader_pending() {
            drain_beam_connect_requests(self, scheduler).await;
            self.drive_selected_dist_group_leader_once(scheduler);
        } else if self.selected_dist_spawn_pending() {
            self.drive_selected_dist_spawn_once(scheduler);
        } else if self.selected_dist_spawn_reply_pending() {
            self.drive_selected_dist_spawn_reply_once(scheduler);
        }

        let admit_later_outbound = !self.selected_dist_outbound_pending();

        if admit_later_outbound {
            flush_pending_off_vm_remote_channel_demonitors(self, scheduler).await;
            flush_pending_dist_demonitors(self, scheduler).await;
            // Reply admission installs the connection's incoming monitor/link
            // before an already completed child can emit its reverse terminal.
            flush_pending_dist_spawn_req_replies(self, scheduler).await;
            if !self.selected_dist_outbound_pending() {
                flush_pending_dist_exits(self, scheduler).await;
                flush_pending_dist_spawn_requests(self, scheduler).await;
                flush_pending_dist_spawn_links(self, scheduler).await;
                flush_pending_dist_spawn_monitors(self, scheduler).await;
                flush_pending_dist_name_monitor_binds(self, scheduler);
                flush_pending_dist_relationship_noprocs(self, scheduler).await;
                flush_pending_dist_link_exits(self, scheduler).await;
                flush_pending_dist_unlinks(self, scheduler).await;
                flush_pending_dist_noproc_replies(self, scheduler).await;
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

async fn maybe_pump_dial<F: Future>(pump: bool, scheduler: &mut Scheduler, fut: F) -> F::Output {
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
        } else {
            // A custom-`epmd_module` dial resolves the peer via BEAM callbacks;
            // pump the scheduler around it (see `maybe_pump_dial`). This drain
            // runs between scheduler batches, so no other code is driving the
            // scheduler during this await. A bare custom-epmd `.await` would
            // therefore deadlock.
            let pump = node.dials_via_epmd_module();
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

/// Establish each off-VM channel monitor, then perform its optional action.
async fn flush_pending_off_vm_remote_channel_monitors(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
) {
    let pending = scheduler.dist_outbox().take_off_vm_channel_monitors();
    for pending_monitor in pending {
        if !scheduler.has_channel_alias(&pending_monitor.ref_) {
            continue;
        }

        let Ok(target_node) = NodeName::parse(pending_monitor.target.node_atom().as_str()) else {
            scheduler
                .dist_outbox()
                .complete_channel_alias_server_down_owned(
                    &pending_monitor.ref_,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("noconnection")),
                );
            continue;
        };
        let monitor = node
            .send_channel_monitor_p(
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
            continue;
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
            continue;
        }

        scheduler
            .dist_outbox()
            .establish_off_vm_channel_monitor(&pending_monitor);

        match pending_monitor.action {
            OffVmRemoteAction::MonitorOnly => continue,
            OffVmRemoteAction::Call { payload, admission } => {
                scheduler
                    .dist_outbox()
                    .commit_off_vm_channel_call(admission, payload);
                continue;
            }
        };
        // `Ok(false)` is benign: a same-batch monitor exit or physical
        // connection replacement may already have retired the old entry.
        // Only a write error leaves the peer's monitor state uncertain.
    }
}

/// Retire connection monitors after a reply or local cancellation consumes
/// the corresponding off-VM alias.
async fn flush_pending_off_vm_remote_channel_demonitors(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
) {
    let pending = scheduler.dist_outbox().take_off_vm_channel_demonitors();
    for entry in pending {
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
}

/// Drain `pending_dist_sends` accumulated by `bif_send` / `bif_send_3` and
/// route each entry through the dist mesh.
///
/// A BIF cannot reach a peer connection, so a remote-pid, `{Name, Node}`, or
/// remote-alias-ref target gets parked on the scheduler's outbound send queue
/// instead of dropped. This helper runs once per
/// drive cycle, between the scheduler batch and the inbound poll, and:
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
async fn flush_pending_dist_sends(node: &mut DreamNode, scheduler: &mut Scheduler) {
    if node.selected_dist_send_pending() {
        return;
    }
    node.flush_dist_send_batch(PendingDistSendBatch::take_from(scheduler))
        .await;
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

    if scheduler.pending_dist_sends().is_empty() {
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
        // so the name is readable without consulting the atom table the flush
        // uses to rebuild the wire form.
        let peer = match send.target() {
            DistSendTarget::Pid { pid, .. } => pid.node_atom(),
            DistSendTarget::AliasRef { alias, .. } => alias.node_atom(),
            DistSendTarget::RegName { node: node_idx, .. } => node_idx.atom().clone(),
        };
        // An unparseable node name cannot name a peer; the flush drops it too.
        let Ok(peer) = NodeName::parse(peer.as_str()) else {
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

impl DreamNode {
    #[must_use]
    pub(crate) fn selected_dist_send_pending(&self) -> bool {
        self.selected_dist_send_head.is_some()
            || self
                .selected_dist_send_ingress
                .as_ref()
                .is_some_and(|pending| !pending.as_slice().is_empty())
    }

    #[must_use]
    pub(crate) fn selected_dist_spawn_pending(&self) -> bool {
        self.selected_dist_spawn_head.is_some()
            || self
                .selected_dist_spawn_ingress
                .as_ref()
                .is_some_and(|pending| !pending.as_slice().is_empty())
    }

    #[must_use]
    pub(crate) fn selected_dist_spawn_reply_pending(&self) -> bool {
        self.selected_dist_spawn_reply_head.is_some()
            || self
                .selected_dist_spawn_reply_ingress
                .as_ref()
                .is_some_and(|pending| !pending.is_empty())
    }

    /// Reject unpublished distributed spawns before a restartable node stop.
    ///
    /// Scheduler homes can already be quiescent, so no further requester query
    /// may be required. The original head and suffix publish exact-reference
    /// noconnection replies through their existing ingress. Installed frames
    /// retain their connection-owned node-down completion.
    pub(crate) fn fail_unpublished_dist_spawns(&mut self, scheduler: &mut Scheduler) {
        if let Some(head) = self.selected_dist_spawn_head.take() {
            if matches!(head.stage, Some(SelectedDistSpawnStage::Installed { .. })) {
                self.selected_dist_spawn_head = Some(head);
            } else {
                let _ = head.fail_noconnection(scheduler);
            }
        }
        if let Some(ingress) = self.selected_dist_spawn_ingress.take() {
            for request in ingress {
                let _ = SelectedDistSpawnHead::new(request).fail_noconnection(scheduler);
            }
        }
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
        if self.selected_dist_send_head.is_none()
            && let Some(ingress) = self.selected_dist_send_ingress.as_mut()
            && let Some(send) = ingress.next()
        {
            self.selected_dist_send_head = Some(SelectedDistSendHead::new_terminal(send));
        }
        if let Some(head) = self.selected_dist_send_head.take() {
            self.selected_dist_send_head = head.retire_terminal(self, scheduler);
            if self.selected_dist_send_head.is_some() {
                return false;
            }
        }
        if self
            .selected_dist_send_ingress
            .as_ref()
            .is_some_and(|ingress| !ingress.as_slice().is_empty())
        {
            return false;
        }
        self.selected_dist_send_ingress = None;
        // These original sources carry no live caller receipt after final halt.
        retire_terminal_source(self.selected_dist_group_leader_head.take());
        retire_terminal_source(self.selected_dist_group_leader_ingress.take());
        retire_terminal_source(self.selected_dist_spawn_head.take());
        retire_terminal_source(self.selected_dist_spawn_ingress.take());
        retire_terminal_source(self.selected_dist_spawn_reply_head.take());
        retire_terminal_source(self.selected_dist_spawn_reply_ingress.take());
        true
    }

    /// Whether an original outbound head or suffix needs another driver turn.
    ///
    /// A parked process can leave bounded encoding or receipt work here. Retry
    /// refusal still needs scheduler and transport progress between turns.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_dist_outbound_pending(&self) -> bool {
        self.selected_dist_send_pending()
            || self.selected_dist_group_leader_pending()
            || self.selected_dist_spawn_pending()
            || self.selected_dist_spawn_reply_pending()
    }

    #[must_use]
    pub(crate) fn selected_dist_group_leader_pending(&self) -> bool {
        self.selected_dist_group_leader_head.is_some()
            || self
                .selected_dist_group_leader_ingress
                .as_ref()
                .is_some_and(|pending| !pending.as_slice().is_empty())
    }

    /// Advance exactly one canonical control while preserving resource refusals.
    pub(crate) fn drive_selected_dist_group_leader_once(&mut self, scheduler: &mut Scheduler) {
        if self.selected_dist_group_leader_head.is_none() {
            self.selected_dist_group_leader_head = self
                .selected_dist_group_leader_ingress
                .as_mut()
                .and_then(Iterator::next);
        }
        let Some(head) = self.selected_dist_group_leader_head.take() else {
            self.selected_dist_group_leader_ingress = None;
            return;
        };
        if head.completion.is_cancelled() {
            drop(head);
        } else if !self.is_connected(&head.target_node)
            && scheduler.connect_state().is_pending(&head.target_node)
        {
            self.selected_dist_group_leader_head = Some(head);
        } else {
            match self.send_group_leader(&head) {
                Err(error) if error.is_retryable() => {
                    self.selected_dist_group_leader_head = Some(head)
                }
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
                }
            }
        }
        if self.selected_dist_group_leader_head.is_none()
            && self
                .selected_dist_group_leader_ingress
                .as_ref()
                .is_some_and(|pending| pending.as_slice().is_empty())
        {
            self.selected_dist_group_leader_ingress = None;
        }
    }

    /// Advance one bounded step of the sole selected distribution FIFO head.
    pub(crate) fn drive_selected_dist_send_once(&mut self, scheduler: &mut Scheduler) {
        if self.selected_dist_send_head.is_none() {
            self.selected_dist_send_head = self
                .selected_dist_send_ingress
                .as_mut()
                .and_then(Iterator::next)
                .map(SelectedDistSendHead::new);
            if self.selected_dist_send_head.is_none() {
                self.selected_dist_send_ingress = None;
                return;
            }
        }
        let head = self
            .selected_dist_send_head
            .take()
            .expect("selected distribution head was installed above");
        if let SelectedDistHeadDrive::Pending(head) = head.drive(self, scheduler) {
            self.selected_dist_send_head = Some(head);
        }
        if self.selected_dist_send_head.is_none()
            && self
                .selected_dist_send_ingress
                .as_ref()
                .is_some_and(|pending| pending.as_slice().is_empty())
        {
            self.selected_dist_send_ingress = None;
        }
    }

    /// Advance one bounded step of the sole selected spawn-request FIFO head.
    pub(crate) fn drive_selected_dist_spawn_once(&mut self, scheduler: &mut Scheduler) {
        if self.selected_dist_spawn_head.is_none() {
            self.selected_dist_spawn_head = self
                .selected_dist_spawn_ingress
                .as_mut()
                .and_then(Iterator::next)
                .map(SelectedDistSpawnHead::new);
            if self.selected_dist_spawn_head.is_none() {
                self.selected_dist_spawn_ingress = None;
                return;
            }
        }
        let head = self
            .selected_dist_spawn_head
            .take()
            .expect("selected distribution spawn head was installed above");
        if let SelectedDistSpawnDrive::Pending(head) = head.drive(self, scheduler) {
            self.selected_dist_spawn_head = Some(head);
        }
        if self.selected_dist_spawn_head.is_none()
            && self
                .selected_dist_spawn_ingress
                .as_ref()
                .is_some_and(|pending| pending.as_slice().is_empty())
        {
            self.selected_dist_spawn_ingress = None;
        }
    }

    /// Advance one bounded step of the sole selected spawn-reply FIFO head.
    pub(crate) fn drive_selected_dist_spawn_reply_once(&mut self, scheduler: &mut Scheduler) {
        if self.selected_dist_spawn_reply_head.is_none() {
            self.selected_dist_spawn_reply_head = self
                .selected_dist_spawn_reply_ingress
                .as_mut()
                .and_then(Iterator::next)
                .map(SelectedDistSpawnReplyHead::new);
            if self.selected_dist_spawn_reply_head.is_none() {
                self.selected_dist_spawn_reply_ingress = None;
                return;
            }
        }
        let head = self
            .selected_dist_spawn_reply_head
            .take()
            .expect("the selected spawn-reply head was installed above");
        if let SelectedDistSpawnReplyDrive::Pending(head) = head.drive(self, scheduler) {
            self.selected_dist_spawn_reply_head = Some(head);
        }
        if self.selected_dist_spawn_reply_head.is_none()
            && self
                .selected_dist_spawn_reply_ingress
                .as_ref()
                .is_some_and(SelectedDistSpawnReplyIngress::is_empty)
        {
            self.selected_dist_spawn_reply_ingress = None;
        }
    }
}

/// Install one selected batch as durable FIFO ingress.
pub(crate) fn flush_dist_sends(
    node: &mut DreamNode,
    pending: Vec<DetachedOwnedDistSend>,
    _atom_table: &dreamvm_atom_table::AtomTable,
) -> std::future::Ready<()> {
    if pending.is_empty() {
        return std::future::ready(());
    }
    assert!(
        !node.selected_dist_outbound_pending(),
        "a later selected distribution batch cannot pass the durable FIFO head"
    );
    node.selected_dist_send_ingress = Some(pending.into_iter());
    std::future::ready(())
}

/// Install one selected distributed-spawn batch as durable FIFO ingress.
fn install_selected_dist_spawn_requests(
    node: &mut DreamNode,
    pending: Vec<PendingDistSpawnRequest>,
) {
    if pending.is_empty() {
        return;
    }
    assert!(
        !node.selected_dist_outbound_pending(),
        "a later selected distribution batch cannot pass the durable FIFO head"
    );
    node.selected_dist_spawn_ingress = Some(SelectedDistSpawnIngress::new(pending));
}

fn install_selected_dist_spawn_replies(
    node: &mut DreamNode,
    pending: OwnedBatchDrain<PendingDistSpawnReply>,
) {
    if pending.is_empty() {
        return;
    }
    assert!(
        !node.selected_dist_outbound_pending(),
        "a later selected distribution batch cannot pass the durable FIFO head"
    );
    node.selected_dist_spawn_reply_ingress = Some(SelectedDistSpawnReplyIngress::new(pending));
}

/// Drain `pending_dist_monitors` accumulated by `bif_monitor_2` /
/// `bif_monitor_3` and route each entry through the dist mesh.
///
/// A BIF cannot reach a peer connection, so a remote-pid target gets parked
/// on the scheduler's outbound monitor queue.
/// This helper runs once per drive cycle, between the scheduler
/// batch and the inbound poll, and:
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
async fn flush_pending_dist_monitors(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler
        .dist_outbox()
        .take_monitors()
        .into_iter()
        .filter(|entry| scheduler.is_alive(&entry.watcher))
        .collect();
    flush_dist_monitors(node, pending, scheduler).await;
}

/// Send monitor setup collected from any scheduler worker.
///
/// The publishing worker has already discarded entries whose watcher died
/// before publication. If setup fails, the coordinator applies a detached
/// `MonitorPExit`; the scheduler's ordinary forward-on-miss path routes it to
/// the watcher's current owner. A transport error also retires the peer: the
/// control lane rejected a frame while the pool still advertised that
/// connection, so later relationships cannot safely reuse it.
pub(crate) async fn flush_dist_monitors(
    node: &mut DreamNode,
    pending: Vec<PendingDistMonitor>,
    scheduler: &mut Scheduler,
) {
    if pending.is_empty() {
        return;
    }
    for mut entry in pending {
        let peer_node = NodeName::parse(entry.target.node_atom().as_str()).ok();
        let current_epoch = peer_node
            .as_ref()
            .and_then(|peer| node.selected_dist_spawn_connection_epoch(peer));
        if entry.connection_epoch.is_none() {
            // A cold request chooses its first actual controller exactly once.
            entry.connection_epoch = current_epoch.clone();
        }
        let result = if current_epoch.is_some() && entry.connection_epoch == current_epoch {
            node.send_monitor_p(&entry.watcher, &entry.target, entry.ref_.clone())
                .await
        } else {
            Ok(false)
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

            publish_selected_noconnection_monitor_exit(
                scheduler,
                entry.watcher,
                entry.ref_,
                object,
            );
        }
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

/// Drain `pending_dist_demonitors` and route each via
/// `DreamNode::send_demonitor_p` (which emits the wire DOP_DEMONITOR_P
/// and removes the local-origin entry from the connection's
/// `local_monitors` table). If the peer is no longer connected the
/// dist substrate has already cleaned up via the nodedown synthesis
/// path (`nodedown_fanout`'s walk over `local_monitors`); the
/// `Ok(false)` from `send_demonitor_p` is silently absorbed since
/// there is no peer to inform.
///
/// A transport error leaves local `monitors_out` cleared but the wire frame
/// unsent and remote `monitors_in` dirty. The connection is therefore
/// retired through the ordinary nodedown path instead of remaining visible
/// with asymmetric relationship state.
async fn flush_pending_dist_demonitors(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_demonitors();
    let inbox = scheduler.dist_inbox_sender();
    flush_dist_demonitors(node, pending, &inbox).await;
}

/// Send monitor teardown collected from any scheduler worker.
pub(crate) async fn flush_dist_demonitors(
    node: &mut DreamNode,
    pending: Vec<PendingDistDemonitor>,
    inbox: &DistInboxSender,
) {
    if pending.is_empty() {
        return;
    }
    for entry in pending {
        let target_node = entry.target.node_atom();
        let peer_node = NodeName::parse(target_node.as_str()).ok();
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
}

/// Drain `pending_dist_links` and route each via `DreamNode::send_link`, which
/// emits `DOP_LINK` and records the `(local, remote)` pair in the connection's
/// link table.
///
/// The BIF has already recorded the local link half. If the peer is not
/// connected, the driver delivers an immediate local `noconnection` link-exit
/// to the linker, matching OTP's
/// `erts_proc_sig_send_link_exit_noconnection` path. The stale local link half
/// is inert and is cleared by a later relink or process exit.
async fn flush_pending_dist_links(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler
        .dist_outbox()
        .take_links()
        .into_iter()
        // Skip if the linker has already exited between the BIF queue and this
        // drain -- its exit-cleanup already walked its links, and there is no
        // dist_links entry yet to clean up (this PendingDistLink never reached
        // the wire). Mirrors the `flush_pending_dist_monitors` dead-watcher skip.
        .filter(|entry| scheduler.is_alive(&entry.local))
        .collect();
    flush_dist_links(node, pending, scheduler).await;
}

/// Send link setups collected from any scheduler worker.
///
/// A failed setup is applied as a targeted distribution event. The scheduler's
/// owner check forwards that completion through the destination inbox if the
/// linker belongs to another worker after publishing the intent. A transport
/// error first retires the peer whose control lane rejected the link, while a
/// genuinely missing peer remains the ordinary `Ok(false)` completion.
pub(crate) async fn flush_dist_links(
    node: &mut DreamNode,
    pending: Vec<PendingDistLink>,
    scheduler: &mut Scheduler,
) {
    for entry in pending {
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

/// Publish remote group-leader controls through the current peer owner.
///
/// The issuing process has already reserved its identity-only queue entry and
/// exact automatic-connect admission. This batch survives the bounded worker
/// channel transfer; transport failure retires the uncertain peer once.
pub(crate) fn flush_dist_group_leaders(
    node: &mut DreamNode,
    pending: Vec<dreamvm_process::PendingDistGroupLeader>,
    _scheduler: &mut Scheduler,
) -> std::future::Ready<()> {
    if !pending.is_empty() {
        assert!(
            !node.selected_dist_outbound_pending(),
            "a later control batch cannot pass the durable outbound head"
        );
        node.selected_dist_group_leader_ingress = Some(pending.into_iter());
    }
    std::future::ready(())
}

/// Drain `pending_dist_exits` and route each via `DreamNode::send_exit2`
/// (which emits `DOP_EXIT2`). `exit/2` is not link-propagated and has no local
/// bookkeeping; an unreachable peer (`Ok(false)`) silently drops the signal
/// (OTP `exit/2` is best-effort and always returned `true` to the caller).
async fn flush_pending_dist_exits(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_exits();
    let inbox = scheduler.dist_inbox_sender();
    flush_dist_exits(node, pending, &inbox).await;
}

/// Send best-effort exit signals collected from any scheduler worker.
///
/// `PendingDistExit` owns a detached reason and creates no local relationship,
/// so delivery has no process-owner completion. A missing peer or source
/// preparation failure is logged and dropped, matching remote `erlang:exit/2`.
/// A physical transport failure retires the uncertain peer and its relationship
/// state before the best-effort signal is forgotten.
pub(crate) async fn flush_dist_exits(
    node: &mut DreamNode,
    pending: Vec<PendingDistExit>,
    inbox: &DistInboxSender,
) {
    use dreamvm_process::DistExitTarget;

    if pending.is_empty() {
        return;
    }
    for entry in pending {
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
}

/// Resolve queued inbound links and monitors with `noproc` before the generic
/// local-exit fanout reads the same connection tables. OTP handles these
/// queued relationship signals in `erts_proc_sig_handle_exit`; established
/// relationships remain for the following actual-reason fanout.
async fn flush_pending_dist_relationship_noprocs(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_relationship_noprocs();
    let inbox = scheduler.dist_inbox_sender();
    flush_dist_relationship_noprocs(node, pending, &inbox).await;
}

/// Resolve relationship setup races collected from any scheduler worker.
pub(crate) async fn flush_dist_relationship_noprocs(
    node: &mut DreamNode,
    pending: Vec<PendingDistRelationshipNoproc>,
    inbox: &DistInboxSender,
) {
    for entry in pending {
        let peer_node = match &entry {
            PendingDistRelationshipNoproc::Link { remote, .. } => remote.node_atom(),
            PendingDistRelationshipNoproc::Monitor { watcher, .. }
            | PendingDistRelationshipNoproc::MonitorName { watcher, .. } => watcher.node_atom(),
        };
        let peer_node = NodeName::parse(peer_node.as_str()).ok();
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
}

/// Drain `pending_dist_link_exits` and route each via
/// `DreamNode::flush_local_link_exit` (which emits the reverse `DOP_EXIT`
/// link-death frame to every remote peer that linked to the dead pid, and
/// drops the connection-level `dist_links` entries). Parked by
/// `ProcessTable::exit_process` when a dying process had a remote link; the
/// local link/monitor half already ran in the scheduler. A transport error to
/// one peer is logged, not fatal (the other peers were still notified).
async fn flush_pending_dist_link_exits(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_link_exits();
    let inbox = scheduler.dist_inbox_sender();
    if let Some(pending) = flush_dist_link_exits(node, pending, &inbox).await {
        scheduler
            .dist_outbox()
            .restore_link_exits(pending)
            .unwrap_or_else(|_| {
                panic!("exclusive scheduler turn received new reverse-exit work during restore")
            });
    }
}

/// Send reverse link-death fanout collected from any scheduler worker.
pub(crate) async fn flush_dist_link_exits(
    node: &mut DreamNode,
    mut pending: PendingDistLinkExitDrain,
    inbox: &DistInboxSender,
) -> Option<PendingDistLinkExitDrain> {
    while let Some(entry) = pending.next() {
        let admission = match node.prepare_reverse_exit_fanout() {
            Ok(admission) => admission,
            Err(()) => {
                pending.restore_front(entry).unwrap_or_else(|_| {
                    panic!("reverse-exit drain already retained an unattempted front entry")
                });
                return Some(pending);
            }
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
    }
    None
}

/// Drain `pending_dist_unlinks` and route each via `DreamNode::send_unlink`
/// (which emits `DOP_UNLINK_ID` and removes the `(local, remote)` pair from the
/// connection's `dist_links` table). The local link half stays in
/// `Process.links` until the inbound `DOP_UNLINK_ID_ACK` clears it. An
/// unreachable peer (`Ok(false)`) drops the frame; no ack arrives and the link
/// is torn down by the eventual nodedown `noconnection` path.
async fn flush_pending_dist_unlinks(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_unlinks();
    let inbox = scheduler.dist_inbox_sender();
    flush_dist_unlinks(node, pending, &inbox).await;
}

/// Send unlink handshakes collected from any scheduler worker.
pub(crate) async fn flush_dist_unlinks(
    node: &mut DreamNode,
    pending: Vec<PendingDistUnlink>,
    inbox: &DistInboxSender,
) {
    if pending.is_empty() {
        return;
    }
    for entry in pending {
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
}

/// Drain `pending_dist_replies` (noproc `DOP_MONITOR_P_EXIT`) accumulated
/// by `apply_dist_events` when a `DistEvent::MonitorP` targets a non-existent
/// local pid.
///
/// OTP replies immediately with `DOP_MONITOR_P_EXIT reason=noproc` when the
/// watched pid is absent. The scheduler cannot reach the wire directly (it has
/// no socket handle); it parks each reply as a
/// [`NoprocReply`] for this helper to flush.
///
/// Per-reply:
/// - Calls `DreamNode::send_monitor_p_exit_noproc(peer_node, to, watcher, ref)`
///   which sends the wire frame and removes the connection's `dist_monitors`
///   entry inserted optimistically by `route_events_to_inbox`.
/// - If the peer is gone (`Ok(false)`) or errors, the reply is silently
///   dropped: the remote node will synthesise a `noconnection` DOWN on
///   disconnect, which is the next-best resolution.
///
/// # OTP citation
///
/// `erts_dsig_send_m_exit(ctx, watcher, watched, ref, am_noproc)`: the
/// watched-dead branch of the inbound `DOP_MONITOR_P` handler.
async fn flush_pending_dist_noproc_replies(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.take_pending_dist_replies();
    let inbox = scheduler.dist_inbox_sender();
    flush_dist_noproc_replies(node, pending, &inbox).await;
}

/// Send immediate inbound-monitor failures collected from any scheduler.
pub(crate) async fn flush_dist_noproc_replies(
    node: &mut DreamNode,
    pending: Vec<NoprocReply>,
    inbox: &DistInboxSender,
) {
    if pending.is_empty() {
        return;
    }
    for reply in pending {
        let res = node
            .send_monitor_p_exit_noproc(
                &reply.peer_node,
                &reply.watched,
                &reply.watcher,
                &reply.ref_,
            )
            .await;
        match res {
            Ok(true) => {}
            Ok(false) => {
                tracing::trace!(
                    target: "dreamvm_node::dist_noproc_reply",
                    peer_node = %reply.peer_node,
                    "noproc MONITOR_P_EXIT: peer not connected, reply dropped"
                );
            }
            Err(e) => {
                quarantine_uncertain_connection(node, &reply.peer_node, inbox);
                tracing::debug!(
                    target: "dreamvm_node::dist_noproc_reply",
                    peer_node = %reply.peer_node,
                    error = %e,
                    "noproc MONITOR_P_EXIT: transport error, peer retired"
                );
            }
        }
    }
}

/// Drain `pending_dist_spawn_requests` accumulated by
/// `erts_internal:dist_spawn_request/4` and send each as a `DOP_SPAWN_REQUEST`
/// to the appropriate remote peer.
///
/// The calling process has already blocked on a `receive` waiting for
/// `{spawn_reply, Ref, ok, Pid}`. This helper fires the wire-level request
/// that will eventually produce that reply (delivered by the incoming
/// `DOP_SPAWN_REPLY` handler via `collect_dist_events` / `apply_dist_events`).
///
/// If the target peer is not connected, delivers an immediate
/// `{spawn_reply, Ref, error, noconnection}` to the waiting process.
///
/// OTP source: `erts_dsig_send_spawn_request`.
async fn flush_pending_dist_spawn_requests(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_spawn_requests();
    flush_dist_spawn_requests(node, pending, scheduler).await;
}

/// Retain selected distributed-spawn requests as one durable FIFO ingress.
pub(crate) async fn flush_dist_spawn_requests(
    node: &mut DreamNode,
    pending: Vec<PendingDistSpawnRequest>,
    _scheduler: &mut Scheduler,
) {
    install_selected_dist_spawn_requests(node, pending);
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
    });
    scheduler.dist_inbox_notify().notify_one();
}

/// Drain `pending_dist_spawn_req_replies` accumulated by the scheduler when
/// it handled incoming `DistEvent::SpawnRequest` events via the inbox path.
///
/// Sends each `DOP_SPAWN_REPLY` back to the remote node that originated the
/// spawn request. If the peer is no longer connected, the reply is silently
/// dropped (the remote will synthesise a `noconnection` error on disconnect).
///
/// OTP citation: the distribution spawn-reply emit path.
async fn flush_pending_dist_spawn_req_replies(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_spawn_replies();
    flush_dist_spawn_replies(node, pending).await;
}

/// Retain selected spawn replies as one source-conserving FIFO ingress.
pub(crate) async fn flush_dist_spawn_replies(
    node: &mut DreamNode,
    pending: OwnedBatchDrain<PendingDistSpawnReply>,
) {
    install_selected_dist_spawn_replies(node, pending);
}

/// Reconcile successful distributed-spawn link replies with the connection.
/// This runs before local link exits so a requester that exits in the same
/// scheduler batch first binds the confirmed child and then sends it the
/// requester's actual exit reason. Abandoned requests instead send the child an
/// immediate `DOP_EXIT` with reason `abandoned` and retain no connection link.
async fn flush_pending_dist_spawn_links(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_spawn_links();
    for entry in pending {
        flush_dist_spawn_link(
            node,
            DetachedDistSpawnLink {
                connection_epoch: entry.connection_epoch,
                peer_node: entry.peer_node,
                requester: entry.requester,
                child: entry.child,
                outcome: match entry.outcome {
                    dreamvm_process::DistSpawnLinkOutcome::Bind => {
                        DetachedDistSpawnLinkOutcome::Bind
                    }
                    dreamvm_process::DistSpawnLinkOutcome::Exit(reason) => {
                        DetachedDistSpawnLinkOutcome::Exit(reason)
                    }
                },
            },
            scheduler,
        )
        .await;
    }
}

/// Record successful distributed-spawn monitors on their connection.
///
/// The reply already installed the requester-side monitor in the process
/// table; this adds the connection-level entry that node-down teardown reads,
/// which the link half has always had and the monitor half did not. A reply
/// that lands after the peer already left the pool gets the same immediate
/// `noconnection` DOWN that [`flush_dist_monitors`] delivers for a monitor
/// whose setup could not be sent.
async fn flush_pending_dist_spawn_monitors(node: &mut DreamNode, scheduler: &mut Scheduler) {
    let pending = scheduler.dist_outbox().take_spawn_monitors();
    flush_dist_spawn_monitors(node, pending, scheduler).await;
}

/// Reconcile distributed-spawn monitors collected from a scheduler worker.
pub(crate) async fn flush_dist_spawn_monitors(
    node: &mut DreamNode,
    pending: Vec<PendingDistSpawnMonitor>,
    scheduler: &mut Scheduler,
) {
    for entry in pending {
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
            continue;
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

/// Reconcile distributed-spawn links collected from a scheduler worker.
pub(crate) async fn flush_dist_spawn_links(
    node: &mut DreamNode,
    pending: Vec<DetachedDistSpawnLink>,
    scheduler: &mut Scheduler,
) {
    for entry in pending {
        flush_dist_spawn_link(node, entry, scheduler).await;
    }
}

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
mod selected_tests {
    use super::*;

    fn selected_test_bif_table() -> dreamvm_bif_erlang::BifTable {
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
        node.complete_transport_activation_for_test().unwrap();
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
                request_ref,
            });
        }
        let worker_request = requests.pop().unwrap();
        let primary_request = requests.pop().unwrap();
        let suffix = requests.pop().unwrap();
        let head = SelectedDistSpawnHead::new(requests.pop().unwrap());
        node.selected_dist_spawn_head = Some(head);
        node.selected_dist_spawn_ingress = Some(SelectedDistSpawnIngress::new(vec![suffix]));
        // There is no peer whose disconnect could bail out a None-epoch reply.
        assert!(node.nodes_connected().is_empty());
        let mut runtime = DistributionRuntime::new(node, None);
        runtime.bind_dynamic_workers(&primary).unwrap();
        primary.test_with_resident_ops(|residents| {
            residents.queue_dist_spawn_request(primary_request)
        });
        runtime
            .try_enqueue_worker_op_for_test(WorkerDistOp::Links(Vec::new()))
            .unwrap_or_else(|_| panic!("first nonspawn batch"));
        runtime
            .try_enqueue_worker_op_for_test(WorkerDistOp::SpawnRequests(vec![worker_request]))
            .unwrap_or_else(|_| panic!("original worker spawn"));
        runtime
            .try_enqueue_worker_op_for_test(WorkerDistOp::Unlinks(Vec::new()))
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
        assert!(matches!(
            runtime.try_take_worker_op_for_test(),
            Some(WorkerDistOp::Links(_))
        ));
        assert!(matches!(
            runtime.try_take_worker_op_for_test(),
            Some(WorkerDistOp::Unlinks(_))
        ));
        assert!(runtime.try_take_worker_op_for_test().is_none());
        assert!(primary.dist_outbox().take_spawn_requests().is_empty());
        assert!(!runtime.node().selected_dist_spawn_pending());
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

        fn take_original_send(scheduler: &mut Scheduler) -> PendingDistSendBatch {
            for _ in 0..200 {
                let batch = PendingDistSendBatch::take_from(scheduler);
                if !batch.is_empty() {
                    return batch;
                }
                let _ = scheduler.run_one();
            }
            panic!("the real fiber must publish its original send");
        }

        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        activate_selected_test_identity(&scheduler, "selected-dist-ack@identity.test");
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("selected-dist-ack@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
            "127.0.0.1:9".parse().unwrap(),
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .expect("construct the disconnected exact-VM node");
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
        node.flush_dist_send_batch(batch).await;
        node.drive_selected_dist_send_once(&mut scheduler);
        assert!(matches!(
            node.selected_dist_send_head
                .as_ref()
                .and_then(|head| head.stage.as_ref()),
            Some(SelectedDistSendStage::TerminalReceipt { admitted: false })
        ));
        assert_eq!(
            completed.load(Ordering::Relaxed),
            0,
            "failure retains the original ACK until publication"
        );
        node.drive_selected_dist_send_once(&mut scheduler);
        assert!(node.selected_dist_send_head.is_none());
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
        node.flush_dist_send_batch(batch).await;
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
        node.drive_selected_dist_send_once(&mut scheduler);
        assert!(
            node.selected_dist_send_head.is_none(),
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
        let batch = take_original_send(&mut scheduler);
        assert_eq!(batch.sends[0].original_connection_id, None);
        let (first_socket, connected) = tokio::join!(listener.accept(), node.connect(&peer));
        let first_socket = first_socket.unwrap();
        connected.unwrap();
        let original = node
            .identity_domain()
            .connected_node_entry(peer.as_atom())
            .unwrap()
            .connection_id;
        node.flush_dist_send_batch(batch).await;
        node.drive_selected_dist_send_once(&mut scheduler);
        node.drive_selected_dist_send_once(&mut scheduler);
        let head = node.selected_dist_send_head.as_ref().unwrap();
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
        node.drive_selected_dist_send_once(&mut scheduler);
        assert!(node.selected_dist_send_head.is_none());
        assert_eq!(node.dist_peer_queue_size(&peer), Some(0));
        for _ in 0..100 {
            let _ = scheduler.run_one();
        }
        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        node.drive_selected_dist_send_once(&mut scheduler);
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
        node.flush_dist_send_batch(terminal_batch).await;
        for _ in 0..200 {
            node.drive_selected_dist_send_once(&mut scheduler);
            if matches!(
                node.selected_dist_send_head
                    .as_ref()
                    .and_then(|head| head.stage.as_ref()),
                Some(SelectedDistSendStage::Installed { .. })
            ) {
                break;
            }
        }
        let terminal_stage = node
            .selected_dist_send_head
            .as_ref()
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
                node.selected_dist_send_head
                    .as_ref()
                    .and_then(|head| head.stage.as_ref()),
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
        flush_dist_links(&mut node, vec![pending], &mut scheduler).await;
        assert_noconnection_exit(selected_exit_message(&mut scheduler, &linker), &remote);
    }

    #[tokio::test]
    async fn selected_spawn_link_bind_cannot_cross_connection_replacement() {
        use erly_erldist_tokio::{
            AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
        };
        let (mut scheduler, module) = selected_receive_scenario();
        activate_selected_test_identity(&scheduler, "selected-spawn@127.0.0.1");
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

        flush_pending_dist_spawn_links(&mut node, &mut scheduler).await;
        assert_noconnection_exit(selected_exit_message(&mut scheduler, &requester), &child);
    }
}
