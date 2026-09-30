//! Scheduler-facing distribution drive step.
//!
//! The scheduler owns process state and parks outbound distribution work on
//! typed queues. `DreamNode` owns peer connections. This module is the single
//! bridge between those owners: each drive step drains scheduler work in signal
//! order, polls peers into the scheduler inbox, and publishes node state back to
//! BEAM-facing registries.

use std::future::Future;
use std::time::Duration;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_distribution::term_conv::{
    SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::OffVmRemoteChannelTarget;
use dreamvm_process::{
    OffVmRemoteAction, PendingDistDemonitor, PendingDistExit, PendingDistLink, PendingDistLinkExit,
    PendingDistLinkExitDrain, PendingDistMonitor, PendingDistRelationshipNoproc,
    PendingDistSpawnLink, PendingDistSpawnMonitor, PendingDistSpawnReply, PendingDistSpawnRequest,
    PendingDistUnlink,
};
use dreamvm_resources::{DistEvent, DistInboxSender, DistMonitorObject, DistMonitorRecipient};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{OwnedBatchDrain, SelectedEtfExitEnvelope, SelectedEtfExitReason};
use dreamvm_sched::{NoprocReply, RunResult, Scheduler};
use dreamvm_term::Pid as DreamPid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{DeferredMagicReferenceSave, OwnedTerm, Ref as DreamRef};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_erldist::{
    PreencodedEtfTerm, PreparedDistFrame, PreparedDistSend, PreparedDistSendFailureKind,
    PreparedDistSendTarget, PreparedDistSpawnReply, PreparedDistSpawnReplyFailureKind,
    PreparedDistSpawnRequest, PreparedDistSpawnRequestFailureKind,
    PreparedFrameAdmissionFailureKind, PreparedFrameCommitFailure, SpawnReplyFlags, SpawnResult,
};
use erly_symbols::NodeName;

#[cfg(feature = "term-heap-kernel-migration")]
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
    fn resolve(self, scheduler: &mut Scheduler) -> Duration {
        match self {
            Self::Fixed(window) => window,
            Self::Adaptive => {
                let has_runnable_work = scheduler.has_runnable_work();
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

/// Scheduler-independent form of one outbound send.
///
/// `PendingDistSend` already owns heap-independent payloads. This form encodes
/// its typed seq-trace token into the detached wire tuple used by the
/// distribution coordinator.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) struct DetachedDistSend {
    target: dreamvm_process::DistSendTarget,
    from: DreamPid,
    msg: dreamvm_term::OffHeapTerm,
    trace_token: Option<dreamvm_term::OffHeapTerm>,
}

/// Scheduler-independent selected distribution send.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct DetachedOwnedDistSend {
    target: dreamvm_process::DistSendTarget,
    from: DreamPid,
    payload: dreamvm_process::ResidentOwnedSendPayload,
    off_vm_call_ref: Option<DreamRef>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEncodedOwnedSource {
    source: OwnedTerm,
    chunks: Vec<Box<[u8]>>,
    saves: Vec<DeferredMagicReferenceSave>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSeqTokenParts {
    label: OwnedTerm,
    flags: i64,
    serial: i64,
    sender: DreamPid,
    last_count: i64,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSeqTokenEnvelope {
    label: OwnedTerm,
    prefix: Box<[u8]>,
    suffix: Box<[u8]>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEncodedSeqToken {
    label: SelectedEncodedOwnedSource,
    prefix: Box<[u8]>,
    suffix: Box<[u8]>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDistRetainedSources {
    message: OwnedTerm,
    token_label: Option<OwnedTerm>,
    message_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    token_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    retirement_incident: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
    Installed {
        peer: NodeName,
    },
}

/// One durable selected distribution FIFO head.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedDistSendHead {
    token_generation: Option<dreamvm_process::SeqTraceGenerationStamp>,
    from: DreamPid,
    target: dreamvm_process::DistSendTarget,
    off_vm_call_ref: Option<DreamRef>,
    stage: Option<SelectedDistSendStage>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDistSpawnWireIdentity {
    peer: NodeName,
    request_id: erly_symbols::Ref,
    from: erly_symbols::Pid,
    group_leader: erly_symbols::Pid,
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    arity: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDistSpawnRetainedSources {
    options: OwnedTerm,
    arguments: OwnedTerm,
    option_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    argument_saves: std::vec::IntoIter<DeferredMagicReferenceSave>,
    retirement_incident: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedDistSpawnHead {
    requester: DreamPid,
    request_ref: dreamvm_term::Ref,
    stage: Option<SelectedDistSpawnStage>,
}

/// Remaining selected spawn requests retained behind the sole active head.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedDistSpawnIngress {
    pending: std::vec::IntoIter<PendingDistSpawnRequest>,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
impl Iterator for SelectedDistSpawnIngress {
    type Item = PendingDistSpawnRequest;

    fn next(&mut self) -> Option<Self::Item> {
        self.pending.next()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedDistSpawnIngress {
    fn drop(&mut self) {
        while let Some(request) = self.pending.next() {
            retire_selected_dist_spawn_request(request);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedDistSpawnReplyHead {
    stage: Option<SelectedDistSpawnReplyStage>,
}

/// Durable suffix behind the sole selected spawn-reply head.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedDistSpawnReplyIngress {
    pending: OwnedBatchDrain<PendingDistSpawnReply>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDistSpawnReplyIngress {
    fn new(pending: OwnedBatchDrain<PendingDistSpawnReply>) -> Self {
        Self { pending }
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Iterator for SelectedDistSpawnReplyIngress {
    type Item = PendingDistSpawnReply;

    fn next(&mut self) -> Option<Self::Item> {
        self.pending.next()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDistSendHead {
    fn new(send: DetachedOwnedDistSend) -> Self {
        let DetachedOwnedDistSend {
            target,
            from,
            payload,
            off_vm_call_ref,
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
            off_vm_call_ref,
            token_generation,
            stage: Some(SelectedDistSendStage::Initial { message, token }),
        }
    }

    fn drive(mut self, node: &mut DreamNode, scheduler: &mut Scheduler) -> SelectedDistHeadDrive {
        if let Some(alias) = self.off_vm_call_ref.as_ref()
            && !matches!(self.stage, Some(SelectedDistSendStage::Installed { .. }))
            && !scheduler.has_channel_alias(alias)
        {
            self.retire_uninstalled();
            return SelectedDistHeadDrive::Complete;
        }
        let stage = self
            .stage
            .take()
            .expect("a retained selected distribution head has one stage");
        let next = match stage {
            SelectedDistSendStage::Initial { message, token } => {
                let Some((peer, wire_target)) = selected_dist_wire_target(&self.target) else {
                    retire_selected_dist_initial(message, token);
                    self.complete_off_vm_failure(scheduler, "noconnection");
                    return SelectedDistHeadDrive::Complete;
                };
                let from = self.from.to_erly();
                let traced = token.is_some();
                let Ok(term_budget) =
                    node.selected_dist_send_term_budget(&peer, &from, &wire_target, traced)
                else {
                    retire_selected_dist_initial(message, token);
                    self.complete_off_vm_failure(scheduler, "noconnection");
                    return SelectedDistHeadDrive::Complete;
                };
                let token = match token {
                    Some(token) => match selected_dist_token_envelope(token) {
                        Ok(token) => Some(token),
                        Err(token) => {
                            tracing::trace!(
                                target: "dreamvm_distribution::dist_send",
                                "selected distribution token envelope allocation rejected",
                            );
                            retire_selected_dist_initial(message, Some(token));
                            self.complete_off_vm_failure(scheduler, "system_limit");
                            return SelectedDistHeadDrive::Complete;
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
                    self.complete_off_vm_failure(scheduler, "system_limit");
                    return SelectedDistHeadDrive::Complete;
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
                        self.complete_off_vm_failure(scheduler, "system_limit");
                        return SelectedDistHeadDrive::Complete;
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
                                self.complete_off_vm_failure(scheduler, "system_limit");
                                return SelectedDistHeadDrive::Complete;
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
                    self.complete_off_vm_failure(scheduler, "system_limit");
                    return SelectedDistHeadDrive::Complete;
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
                        self.complete_off_vm_failure(scheduler, "system_limit");
                        return SelectedDistHeadDrive::Complete;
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
                    self.complete_off_vm_failure(scheduler, "system_limit");
                    return SelectedDistHeadDrive::Complete;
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
                let message = match PreencodedEtfTerm::try_from_chunks(message_chunks) {
                    Ok(message) => message,
                    Err(error) => {
                        let (_, chunks) = error.into_parts();
                        drop(chunks);
                        retire_selected_owned(message_source);
                        if let Some(token) = token {
                            retire_selected_dist_encoded(token.label);
                        }
                        self.complete_off_vm_failure(scheduler, "system_limit");
                        return SelectedDistHeadDrive::Complete;
                    }
                };
                let (trace_token, token_label, token_saves) = match token {
                    Some(token) => {
                        let SelectedEncodedOwnedSource {
                            source,
                            chunks,
                            saves,
                        } = token.label;
                        match PreencodedEtfTerm::try_from_wrapped_chunks(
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
                                self.complete_off_vm_failure(scheduler, "system_limit");
                                return SelectedDistHeadDrive::Complete;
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
                    self.complete_off_vm_failure(scheduler, "noconnection");
                    return SelectedDistHeadDrive::Complete;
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
                        self.complete_off_vm_failure(scheduler, "system_limit");
                        return SelectedDistHeadDrive::Complete;
                    }
                }
            },
            SelectedDistSendStage::Prepared {
                peer,
                frame,
                mut retained,
            } => {
                let commit = node.commit_selected_dist_send(&peer, frame, &self.from, || {
                    if self.token_generation.as_ref().is_some_and(|stamp| !stamp.is_current()) {
                        return Err(SelectedDistPublicationFailure::More);
                    }
                    retained.publish_one_magic_reference()?;
                    if self.token_generation.as_ref().is_some_and(|stamp| !stamp.is_current()) {
                        return Err(SelectedDistPublicationFailure::More);
                    }
                    Ok(())
                });
                match commit {
                    Ok(()) => {
                        retained.retire();
                        SelectedDistSendStage::Installed { peer }
                    }
                    Err(crate::node::SelectedNodePreparedCommitFailure::NoConnection {
                        frame,
                        ..
                    }) => {
                        drop(frame);
                        retained.retire();
                        self.complete_off_vm_failure(scheduler, "noconnection");
                        return SelectedDistHeadDrive::Complete;
                    }
                    Err(crate::node::SelectedNodePreparedCommitFailure::Peer(failure)) => {
                        use dreamvm_distribution::SelectedPreparedSendCommitFailure as Failure;
                        match failure {
                            Failure::Routability { frame, .. } => {
                                drop(frame);
                                retained.retire();
                                self.complete_off_vm_failure(scheduler, "noconnection");
                                return SelectedDistHeadDrive::Complete;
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
                                    self.complete_off_vm_failure(scheduler, "system_limit");
                                    return SelectedDistHeadDrive::Complete;
                                }
                            }
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::More,
                                frame,
                            }) => {
                                if self.token_generation.as_ref().is_some_and(|stamp| !stamp.is_current()) {
                                    drop(frame);
                                    self.token_generation = None;
                                    SelectedDistSendStage::Initial {
                                        message: retained.into_untraced_message(),
                                        token: None,
                                    }
                                } else {
                                    SelectedDistSendStage::Prepared { peer, frame, retained }
                                }
                            },
                            Failure::Precommit(PreparedFrameCommitFailure::Publication {
                                error: SelectedDistPublicationFailure::Terminal { incident },
                                frame,
                            }) => {
                                drop(frame);
                                retained.retirement_incident |= incident;
                                retained.retire();
                                self.complete_off_vm_failure(scheduler, "system_limit");
                                return SelectedDistHeadDrive::Complete;
                            }
                            Failure::Installed(error) => {
                                let inbox = scheduler.dist_inbox_sender();
                                quarantine_uncertain_connection(node, &peer, &inbox);
                                tracing::trace!(
                                    target: "dreamvm_distribution::dist_send",
                                    %error,
                                    "selected distribution frame installed before transport failure; peer retired",
                                );
                                retained.retire();
                                self.complete_off_vm_failure(scheduler, "noconnection");
                                return SelectedDistHeadDrive::Complete;
                            }
                        }
                    }
                }
            }
            SelectedDistSendStage::Installed { peer } => {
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

    fn complete_off_vm_failure(&self, scheduler: &mut Scheduler, reason: &'static str) {
        let Some(alias) = self.off_vm_call_ref.as_ref() else {
            return;
        };
        scheduler
            .dist_outbox()
            .complete_channel_alias_server_down_owned(
                alias,
                OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
            );
    }

    fn retire_uninstalled(mut self) {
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
            SelectedDistSendStage::Installed { .. } => {
                unreachable!("an installed distribution head cannot retire as unpublished")
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDistSpawnHead {
    fn new(request: PendingDistSpawnRequest) -> Self {
        let PendingDistSpawnRequest {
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
            requester: from.clone(),
            request_ref: request_ref.clone(),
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
                let Ok(term_budget) = node.selected_dist_spawn_request_term_budget(
                    &identity.peer,
                    &identity.request_id,
                    &identity.from,
                    &identity.group_leader,
                    &identity.module,
                    &identity.function,
                    identity.arity,
                ) else {
                    retire_selected_dist_spawn_initial(options, arguments);
                    return self.fail_noconnection(scheduler);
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
                let options = match PreencodedEtfTerm::try_from_chunks(option_chunks) {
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
                let arguments = match PreencodedEtfTerm::try_from_chunks(argument_chunks) {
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
            } => match node.prepare_selected_dist_spawn_request(&peer, request) {
                Ok(frame) => SelectedDistSpawnStage::Prepared {
                    peer,
                    frame,
                    retained,
                },
                Err(crate::node::SelectedNodePreparedSpawnRequestFailure::NoConnection {
                    request,
                    ..
                }) => {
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
                let commit = node.commit_selected_dist_send(&peer, frame, &self.requester, || {
                    retained.publish_one_magic_reference()
                });
                match commit {
                    Ok(()) => {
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
                    Ok(()) => SelectedDistSpawnReplyStage::Installed { peer },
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistSpawnReplyDrive {
    Pending(SelectedDistSpawnReplyHead),
    Complete,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistSpawnDrive {
    Pending(SelectedDistSpawnHead),
    Complete,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistHeadDrive {
    Pending(SelectedDistSendHead),
    Complete,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedDistPublicationFailure {
    More,
    Terminal { incident: bool },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDistRetainedSources {
    fn into_untraced_message(self) -> OwnedTerm {
        let Self { message, token_label, message_saves, token_saves, retirement_incident } = self;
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_owned(source: OwnedTerm) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))).is_err()
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_dist_spawn_request(request: PendingDistSpawnRequest) {
    let PendingDistSpawnRequest {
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
        target_node,
        from,
        group_leader,
        module,
        function,
        arity,
        request_ref,
    ));
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dist_i64_wire_len(value: i64) -> usize {
    if (0..=255).contains(&value) {
        return 2;
    }
    if (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&value) {
        return 5;
    }
    3 + selected_dist_i64_digits(value)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dist_i64_digits(value: i64) -> usize {
    let bytes = value.unsigned_abs().to_le_bytes();
    bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map(|index| index + 1)
        .unwrap_or(1)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dist_atom_wire_len(atom: &erly_symbols::Atom) -> Option<usize> {
    let bytes = atom.as_bytes();
    u16::try_from(bytes.len()).ok()?;
    Some(if bytes.len() <= u8::MAX as usize {
        2 + bytes.len()
    } else {
        3 + bytes.len()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dist_pid_wire_len(pid: &erly_symbols::Pid) -> Option<usize> {
    selected_dist_atom_wire_len(pid.node())?.checked_add(13)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn write_selected_dist_pid(pid: &erly_symbols::Pid, out: &mut Vec<u8>) -> Option<()> {
    out.push(88);
    write_selected_dist_atom(pid.node(), out)?;
    out.extend_from_slice(&pid.id().to_be_bytes());
    out.extend_from_slice(&pid.serial().to_be_bytes());
    out.extend_from_slice(&pid.creation().to_be_bytes());
    Some(())
}

#[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    sends: Vec<DetachedDistSend>,
    #[cfg(feature = "term-heap-kernel-migration")]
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let sends = detach_dist_sends(scheduler.dist_outbox().take_sends());
        #[cfg(feature = "term-heap-kernel-migration")]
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
    peer_node: NodeName,
    requester: DreamPid,
    child: DreamPid,
    outcome: DetachedDistSpawnLinkOutcome,
}

pub(crate) enum DetachedDistSpawnLinkOutcome {
    /// Reconcile the successful remote child with the requester's local link.
    Bind,
    /// Tear down the remote relationship with this detached exit reason.
    Exit(
        #[cfg(not(feature = "term-heap-kernel-migration"))] dreamvm_term::OffHeapTerm,
        #[cfg(feature = "term-heap-kernel-migration")] dreamvm_term::OwnedTerm,
    ),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Sends(Vec<DetachedDistSend>),
    #[cfg(feature = "term-heap-kernel-migration")]
    Sends(Vec<DetachedOwnedDistSend>),
    Demonitors(Vec<PendingDistDemonitor>),
    #[cfg(feature = "term-heap-kernel-migration")]
    GroupLeaders(Vec<dreamvm_process::PendingDistGroupLeader>),
    Exits(Vec<PendingDistExit>),
    SpawnRequests(Vec<PendingDistSpawnRequest>),
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    SpawnReplies(Vec<PendingDistSpawnReply>),
    #[cfg(feature = "term-heap-kernel-migration")]
    SpawnReplies(OwnedBatchDrain<PendingDistSpawnReply>),
    SpawnLinks(Vec<DetachedDistSpawnLink>),
    SpawnMonitors(Vec<PendingDistSpawnMonitor>),
    RelationshipNoprocs(Vec<PendingDistRelationshipNoproc>),
    LinkExits(PendingDistLinkExitDrain),
    Unlinks(Vec<PendingDistUnlink>),
    NoprocReplies(Vec<NoprocReply>),
}

pub(crate) fn detach_dist_spawn_links(
    pending: Vec<PendingDistSpawnLink>,
) -> Vec<DetachedDistSpawnLink> {
    pending
        .into_iter()
        .map(|entry| DetachedDistSpawnLink {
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn detach_dist_sends(
    pending: Vec<dreamvm_process::PendingDistSend>,
) -> Vec<DetachedDistSend> {
    pending
        .into_iter()
        .map(|send| {
            let (target, from, msg, token) = send.into_parts();
            let trace_token = token
                .as_ref()
                .map(|token| dreamvm_term::OffHeapTerm::detach(&token.to_token_tuple(&from)));
            DetachedDistSend {
                target,
                from,
                msg,
                trace_token,
            }
        })
        .collect()
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn detach_owned_dist_sends(
    pending: Vec<dreamvm_process::PendingOwnedDistSend>,
) -> Vec<DetachedOwnedDistSend> {
    pending
        .into_iter()
        .map(|send| {
            let off_vm_call_ref = send.off_vm_call_ref().cloned();
            let (target, from, payload) = send.into_parts();
            DetachedOwnedDistSend {
                target,
                from,
                payload,
                off_vm_call_ref,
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
    for peer in scheduler.dist_spawn_cleanup_quarantined_peers() {
        if !node.is_connected(&peer) {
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

    /// Route an already-claimed batch of outbound distribution sends through
    /// this node's peer pool.
    ///
    /// This is one step of [`Self::drive_scheduler_once`] exposed on its own,
    /// for a caller that drives the wire by hand -- polling peers and applying
    /// inbound events itself rather than calling a whole drive cycle. Such a
    /// caller still owes this step, because the scheduler's outbound send
    /// queue is where every remote-target send lands: a BEAM `Pid ! Msg` to a
    /// remote pid, and equally a Rust host's `HostOp::Send` with a remote
    /// `SendDest`.
    /// A pg scope's `discover` / `local_data` / `update` protocol traffic
    /// reaches distribution this way and no other.
    ///
    /// The cross-node pg harnesses
    /// (`dreamvm-node/tests/pg_cross_node_convergence.rs` and
    /// `dreamvm-acceptance/tests/dynamic_member.rs`) are those callers, and
    /// they route through here rather than re-deriving the [`DistSendTarget`]
    /// arm: the opcode selection (`DOP_SEND` / `DOP_REG_SEND` /
    /// `DOP_ALIAS_SEND`, each with its seq_trace `_TT` variant) is real
    /// protocol logic, and a second copy of it living in a test harness would
    /// drift from this one and start certifying the wrong wire shape.
    ///
    /// The claim is a separate step ([`PendingDistSendBatch::take_from`])
    /// because the batch is detached from the scheduler that produced it. A
    /// caller whose scheduler lives behind a lock another thread also
    /// drives claims under that lock and releases it before awaiting here,
    /// which is the same separation the multi-worker runtime already makes
    /// when a sibling scheduler publishes its sends to the pool owner.
    ///
    /// [`DistSendTarget`]: dreamvm_process::DistSendTarget
    ///
    /// # Cancellation
    ///
    /// The selected runtime installs the complete batch into its durable FIFO
    /// before returning an already-ready future, so later cancellation cannot
    /// drop the claimed source. The default runtime writes inside the future
    /// and still requires callers to let a started call finish.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn flush_dist_send_batch(&mut self, batch: PendingDistSendBatch) {
        if batch.sends.is_empty() {
            return;
        }
        flush_dist_sends(self, batch.sends, &batch.atom_table).await;
    }

    /// Install one selected batch into the durable distribution FIFO.
    ///
    /// Installation occurs before this method returns. The ready future keeps
    /// the common caller shape without retaining the batch across a yield.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn flush_dist_send_batch(&mut self, batch: PendingDistSendBatch) -> std::future::Ready<()> {
        flush_dist_sends(self, batch.sends, &batch.atom_table)
    }

    async fn drive_scheduler_once_with_read_policy(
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
        #[cfg(feature = "term-heap-kernel-migration")]
        let admit_new_outbound = !self.selected_dist_outbound_pending();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let admit_new_outbound = true;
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
            #[cfg(feature = "term-heap-kernel-migration")]
            if !self.selected_dist_outbound_pending() {
                let pending = scheduler.dist_outbox().take_group_leaders();
                flush_dist_group_leaders(self, pending, scheduler).await;
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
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

        #[cfg(feature = "term-heap-kernel-migration")]
        let admit_later_outbound = !self.selected_dist_outbound_pending();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let admit_later_outbound = true;
        if admit_later_outbound {
            flush_pending_off_vm_remote_channel_demonitors(self, scheduler).await;
            flush_pending_dist_demonitors(self, scheduler).await;
            flush_pending_dist_exits(self, scheduler).await;
            flush_pending_dist_spawn_requests(self, scheduler).await;
            flush_pending_dist_spawn_req_replies(self, scheduler).await;
            flush_pending_dist_spawn_links(self, scheduler).await;
            flush_pending_dist_spawn_monitors(self, scheduler).await;
            flush_pending_dist_name_monitor_binds(self, scheduler);
            flush_pending_dist_relationship_noprocs(self, scheduler).await;
            flush_pending_dist_link_exits(self, scheduler).await;
            flush_pending_dist_unlinks(self, scheduler).await;
            flush_pending_dist_noproc_replies(self, scheduler).await;
        }

        self.drain_busy_dist_suspends(&inbox);
        self.backstop_flush_dist();
        self.drain_busy_dist_resumes(&inbox);
        // Resolve adaptive timing only after every connection drain and
        // awaited outbound operation. Sampling at drive entry lets that work
        // consume a receive deadline before the quiet-peer read even starts.
        let read_window = read_policy.resolve(scheduler);
        let poll_result = self.poll_all_with_read_window(&inbox, read_window).await;

        for peer_name in
            dreamvm_bif_erlang::lifecycle::drain_disconnect_requests_on(&scheduler.vm_registries())
        {
            if let Ok(peer_name) = NodeName::parse(&peer_name) {
                if let Err(error) = self.disconnect_and_fanout(&peer_name, &inbox).await {
                    tracing::warn!(
                        peer = %peer_name,
                        %error,
                        "dist: requested disconnect retains teardown for admission retry",
                    );
                }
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
                    #[cfg(feature = "term-heap-kernel-migration")]
                    RunResult::ResidentActionWait(_) | RunResult::ProfileDeliveryWait => {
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Ok(node_atom) = erly_symbols::Atom::from_utf8(req.node.as_str().as_bytes()) {
                scheduler.fire_node_monitors(&node_atom);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            scheduler.dist_inbox_sender().push(DistEvent::MonitorNodeConnectFailed {
                node: req.node.clone(), primary: true,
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            scheduler.dist_outbox().complete_channel_alias_server_down(
                &pending_monitor.ref_,
                Term::atom(erly_symbols::Atom::known("noconnection")),
            );
            #[cfg(feature = "term-heap-kernel-migration")]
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
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            scheduler.dist_outbox().complete_channel_alias_server_down(
                &pending_monitor.ref_,
                Term::atom(erly_symbols::Atom::known("noconnection")),
            );
            #[cfg(feature = "term-heap-kernel-migration")]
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
        #[cfg(feature = "term-heap-kernel-migration")]
        match pending_monitor.action {
            OffVmRemoteAction::MonitorOnly => continue,
            OffVmRemoteAction::Call { payload, admission } => {
                scheduler
                    .dist_outbox()
                    .commit_off_vm_channel_call(admission, payload);
                continue;
            }
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let OffVmRemoteAction::Call(envelope) = &pending_monitor.action else {
            continue;
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let from = pending_monitor.wire_watcher.clone();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let sent = match &pending_monitor.target {
            OffVmRemoteChannelTarget::Pid(pid) => {
                node.send(pid, envelope, Some(&from), false, None).await
            }
            OffVmRemoteChannelTarget::Name { node: peer, name } => {
                let peer = NodeName::parse(peer.as_str()).map_err(|error| {
                    NodeCoordError::InvalidNodeName {
                        name: peer.as_str().to_owned(),
                        reason: error.to_string(),
                    }
                });
                match peer {
                    Ok(peer) => {
                        // Code-server gossip is emitted by the node driver
                        // itself, not by a BEAM process, so there is no active
                        // seq_trace token to carry.
                        node.send_reg(&peer, name.as_str(), envelope, &from, false, None)
                            .await
                    }
                    Err(error) => Err(error),
                }
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if sent.is_ok() {
            continue;
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let rollback = node
            .rollback_channel_monitor_p(&target_node, &pending_monitor.ref_)
            .await;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        scheduler
            .dist_outbox()
            .forget_off_vm_channel_monitor(&pending_monitor.ref_);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        scheduler.dist_outbox().complete_channel_alias_server_down(
            &pending_monitor.ref_,
            Term::atom(erly_symbols::Atom::known("noconnection")),
        );
        // `Ok(false)` is benign: a same-batch monitor exit or physical
        // connection replacement may already have retired the old entry.
        // Only a write error leaves the peer's monitor state uncertain.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if rollback.is_err() {
            let inbox = scheduler.dist_inbox_sender();
            quarantine_uncertain_connection(node, &target_node, &inbox);
        }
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

/// Send a detached batch collected from any scheduler worker.
///
/// `PendingDistSend` owns its message off-heap, so moving the batch between
/// scheduler threads does not retain a process heap. The distribution runtime
/// uses this entry point to serialize every worker's outbound sends through
/// its one peer-pool owner.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) async fn flush_dist_sends(
    node: &mut DreamNode,
    pending: Vec<DetachedDistSend>,
    atom_table: &dreamvm_atom_table::AtomTable,
) {
    use dreamvm_process::DistSendTarget;
    for send in pending {
        let from = send.from;
        match send.target {
            DistSendTarget::Pid {
                pid: target,
                priority,
            } => {
                tracing::trace!(
                    target: "dreamvm_distribution::dist_send",
                    kind = "pid",
                    target_pid = target.id(),
                    from = from.id(),
                    "dist_send",
                );
                let res = node
                    .send(
                        &target,
                        &send.msg,
                        Some(&from),
                        priority,
                        send.trace_token.as_ref(),
                    )
                    .await;
                if let Err(ref e) = res {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "pid",
                        err = %e,
                        "dist_send err",
                    );
                }
            }
            DistSendTarget::RegName {
                name,
                node: node_idx,
                priority,
            } => {
                let Some(reg_name) = atom_table.by_index(name) else {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "reg_name",
                        "dist_send name atom not interned, drop",
                    );
                    continue;
                };
                let Some(peer_node) = atom_table.by_index(node_idx) else {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "reg_name",
                        "dist_send node atom not interned, drop",
                    );
                    continue;
                };
                let Ok(peer_node) = NodeName::parse(&peer_node) else {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "reg_name",
                        "dist_send node atom is not a valid node name, drop",
                    );
                    continue;
                };
                tracing::trace!(
                    target: "dreamvm_distribution::dist_send",
                    kind = "reg_name",
                    name = %reg_name,
                    node = %peer_node,
                    from = from.id(),
                    "dist_send",
                );
                let res = node
                    .send_reg(
                        &peer_node,
                        &reg_name,
                        &send.msg,
                        &from,
                        priority,
                        send.trace_token.as_ref(),
                    )
                    .await;
                if let Err(ref e) = res {
                    tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "reg_name",
                        err = %e,
                        "dist_send err",
                    );
                }
            }
            // Remote process alias send. The alias ref was minted on a remote
            // node (alias.node() names the peer). The peer resolves it in its
            // local alias_table; silent drop if the alias has been deregistered
            // (OTP semantics for expired alias). We also drop silently on
            // NoConnection (fire-and-forget, same as DOP_SEND on an unreachable
            // peer) or if the peer did not negotiate the relevant DFLAG
            // (send_alias returns Ok(false)).
            //
            // Ordinary send -> DOP_ALIAS_SEND (op 33). An EEP-76 `[priority]`
            // send whose peer negotiated DFLAG_ALTACT_SIG -> DOP_ALTACT_SIG_SEND
            // (op 37) with the PRIO flag; the priority bit falls back to an
            // ordinary alias send when the peer lacks DFLAG_ALTACT_SIG.
            //
            // OTP citation: dist.c:1642-1655 (altact/prio emit) + dist.c:1675-1681
            // (alias-send emit), dist.c:2555-2576 / 2579+ (receive).
            DistSendTarget::AliasRef { alias, priority } => {
                let peer_name = alias.node_atom().as_str().to_owned();
                tracing::trace!(
                    target: "dreamvm_distribution::dist_send",
                    kind = "alias_ref",
                    peer = %peer_name,
                    from = from.id(),
                    priority,
                    "dist_send",
                );
                let res = node
                    .send_alias(alias, &send.msg, &from, priority, send.trace_token.as_ref())
                    .await;
                match &res {
                    Ok(false) => tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "alias_ref",
                        "dist_send alias: dflag_alias not negotiated, drop",
                    ),
                    Err(e) => tracing::trace!(
                        target: "dreamvm_distribution::dist_send",
                        kind = "alias_ref",
                        err = %e,
                        "dist_send alias err, drop",
                    ),
                    Ok(true) => {}
                }
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_DIST_ETF_WORK_BUDGET: usize = 64;

#[cfg(feature = "term-heap-kernel-migration")]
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

    #[must_use]
    pub(crate) fn selected_dist_outbound_pending(&self) -> bool {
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
                Err(error) if error.is_retryable() => self.selected_dist_group_leader_head = Some(head),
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod detached_send_tests {
    use dreamvm_process::{DistSendTarget, PendingDistSend, SeqTraceToken};
    use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Term, VmIdentityDomain};
    use erly_symbols::Pid;

    use super::detach_dist_sends;

    #[test]
    fn detached_batch_can_cross_from_a_scheduler_to_the_coordinator() {
        let from = Pid::new("nonode@nohost".parse().unwrap(), 7, 0, 0);
        let target = Pid::new("peer@127.0.0.1".parse().unwrap(), 11, 0, 1);
        let identity_domain = VmIdentityDomain::new();
        let from = identity_domain
            .classify_pid(from, None)
            .expect("valid local pid");
        let token = SeqTraceToken {
            label: Term::tuple(vec![Term::int(1), Term::int(2)]),
            sender: Some(from.clone()),
            ..SeqTraceToken::default()
        };
        let batch = detach_dist_sends(vec![PendingDistSend::new(
            DistSendTarget::Pid {
                pid: DreamPid::external(target),
                priority: false,
            },
            from,
            OffHeapTerm::detach(&Term::int(42)),
            Some(token),
        )]);

        let len = std::thread::spawn(move || batch.len())
            .join()
            .expect("detached distribution batch crosses a thread boundary");
        assert_eq!(len, 1);
    }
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
    for entry in pending {
        let peer_node = NodeName::parse(entry.target.node_atom().as_str()).ok();
        let result = node
            .send_monitor_p(&entry.watcher, &entry.target, entry.ref_.clone())
            .await;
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            scheduler.apply_dist_events(vec![DistEvent::MonitorPExit {
                recipient: DistMonitorRecipient::Process(entry.watcher),
                ref_: entry.ref_,
                from: object,
                reason: dreamvm_term::OffHeapTerm::detach(&Term::atom(erly_symbols::Atom::known(
                    "noconnection",
                ))),
            }]);
            #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let noconnection = dreamvm_term::Term::atom(
            erly_symbols::Atom::from_utf8(b"noconnection").expect("noconnection is a valid atom"),
        );
        scheduler.apply_dist_events(vec![DistEvent::Exit {
            to: local.clone(),
            from: remote.clone(),
            reason: dreamvm_term::OffHeapTerm::detach(&noconnection),
            link_exit: true,
            trace_token: None,
        }]);
    }
    #[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_token,
            priority,
        } = entry;
        // Pid target -> DOP_EXIT2; alias (ref) target -> DOP_ALTACT_SIG_SEND
        // exit. OTP `send_exit_signal_bif` routes both through
        // `erts_dsig_send_exit2`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = match to {
            DistExitTarget::Pid(to) => node.send_exit2(&target_node, &from, &to, &reason).await,
            DistExitTarget::Alias(alias) => {
                node.send_exit2_alias(&target_node, &from, &alias, &reason, priority)
                    .await
            }
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let result = match to {
            DistExitTarget::Pid(to) => {
                node.send_exit2_owned_with_token(&target_node, &from, &to, reason, trace_token, priority)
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = node
            .flush_local_link_exit(admission, &pid, &reason, trace_token.as_ref())
            .await;
        #[cfg(feature = "term-heap-kernel-migration")]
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

/// Send distributed-spawn requests collected from any scheduler worker.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) async fn flush_dist_spawn_requests(
    node: &mut DreamNode,
    pending: Vec<PendingDistSpawnRequest>,
    scheduler: &mut Scheduler,
) {
    if pending.is_empty() {
        return;
    }
    for entry in pending {
        let result = node
            .send_spawn_request(
                &entry.target_node,
                &entry.from,
                &entry.group_leader,
                entry.module.as_str(),
                entry.function.as_str(),
                entry.arity,
                &entry.args,
                entry.request_ref.clone(),
                entry.options.as_term(),
            )
            .await;
        match result {
            Ok(true) => {}
            Ok(false) => {
                // Peer not connected: deliver immediate error reply.
                tracing::trace!(
                    target: "dreamvm_node::dist_spawn_request",
                    target_node = %entry.target_node,
                    "dist_spawn_request: peer not connected, delivering noconnection reply"
                );
                deliver_noconnection_spawn_reply(entry.from, entry.request_ref, scheduler);
            }
            Err(e) => {
                tracing::debug!(
                    target: "dreamvm_node::dist_spawn_request",
                    target_node = %entry.target_node,
                    error = %e,
                    "dist_spawn_request: transport error, delivering noconnection reply"
                );
                deliver_noconnection_spawn_reply(entry.from, entry.request_ref, scheduler);
            }
        }
    }
}

/// Retain selected distributed-spawn requests as one durable FIFO ingress.
#[cfg(feature = "term-heap-kernel-migration")]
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

/// Send distributed-spawn replies collected from any scheduler worker.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) async fn flush_dist_spawn_replies(
    node: &mut DreamNode,
    pending: Vec<PendingDistSpawnReply>,
) {
    if pending.is_empty() {
        return;
    }
    for entry in pending {
        let res = node
            .send_spawn_reply(
                &entry.peer_node,
                &entry.to,
                entry.request_id.clone(),
                entry.result.clone(),
                &entry.error_reason,
                entry.link_setup,
                entry.monitor_setup,
            )
            .await;
        match res {
            Ok(true) => {}
            Ok(false) => {
                tracing::trace!(
                    target: "dreamvm_node::dist_spawn_reply",
                    peer_node = %entry.peer_node,
                    "spawn_reply: peer not connected, reply dropped"
                );
            }
            Err(e) => {
                tracing::debug!(
                    target: "dreamvm_node::dist_spawn_reply",
                    peer_node = %entry.peer_node,
                    error = %e,
                    "spawn_reply: transport error, reply dropped"
                );
            }
        }
    }
}

/// Retain selected spawn replies as one source-conserving FIFO ingress.
#[cfg(feature = "term-heap-kernel-migration")]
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
        if node.bind_spawn_reply_monitor(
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        scheduler.apply_dist_events(vec![DistEvent::MonitorPExit {
            recipient: DistMonitorRecipient::Process(entry.watcher),
            ref_: entry.ref_,
            from: DistMonitorObject::Pid(entry.child),
            reason: dreamvm_term::OffHeapTerm::detach(&Term::atom(erly_symbols::Atom::known(
                "noconnection",
            ))),
        }]);
        #[cfg(feature = "term-heap-kernel-migration")]
        publish_selected_noconnection_monitor_exit(
            scheduler,
            entry.watcher,
            entry.ref_,
            DistMonitorObject::Pid(entry.child),
        );
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
    match entry.outcome {
        DetachedDistSpawnLinkOutcome::Exit(reason) => {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let result = node
                .send_spawn_link_exit(
                    &entry.peer_node,
                    &entry.requester,
                    &entry.child,
                    reason.as_term(),
                )
                .await;
            #[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;

    fn selected_test_bif_table() -> dreamvm_bif_erlang::BifTable {
        use dreamvm_bif_erlang::BifTable;
        use dreamvm_bif_traits::{
            BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall,
        };
        use dreamvm_error::{BifCostMetadata, BifVisibility};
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
        let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    #[test]
    fn scheduler_work_uses_the_busy_peer_window() {
        assert_eq!(
            poll_read_window(true, false, None),
            crate::node::BUSY_POLL_READ_WINDOW
        );
        assert_eq!(
            poll_read_window(false, true, Some(Duration::ZERO)),
            crate::node::BUSY_POLL_READ_WINDOW
        );
    }

    #[test]
    fn idle_peer_wait_is_full_but_never_outlives_a_timer() {
        assert_eq!(
            poll_read_window(false, false, None),
            crate::node::POLL_READ_WINDOW
        );
        assert_eq!(
            poll_read_window(false, false, Some(Duration::from_millis(7))),
            Duration::from_millis(7)
        );
        assert_eq!(
            poll_read_window(false, false, Some(Duration::from_secs(1))),
            crate::node::POLL_READ_WINDOW
        );
        assert_eq!(
            poll_read_window(false, false, Some(Duration::ZERO)),
            Duration::ZERO
        );
    }

    #[test]
    fn adaptive_peer_window_samples_after_earlier_drive_work() {
        let mut scheduler = new_test_scheduler();
        let clock = scheduler.enable_virtual_clock();
        clock.freeze();

        let pid = scheduler.test_admit_resident(dreamvm_process::SpawnOpts::default());
        let now =
            u64::try_from(scheduler.vm_registries().virtual_clock.mono_ns().max(0) / 1_000_000)
                .unwrap();
        scheduler.test_arm_receive_timer(&pid, now + 125, 0);
        let early_window = scheduler
            .time_until_next_timer()
            .expect("armed receive timer has a deadline");
        assert!(early_window > Duration::ZERO);

        // The policy is carried across connection draining and awaited
        // outbound work, then resolved at the poll boundary. Model that work
        // consuming the whole early sample before polling begins.
        clock.advance(early_window + Duration::from_millis(1));
        assert_eq!(
            PeerReadPolicy::Adaptive.resolve(&mut scheduler),
            Duration::ZERO,
            "the peer read must observe a timer that became due during earlier drive work"
        );
    }

    /// A throwaway VM-owned reference for tests.
    fn test_ref(scheduler: &Scheduler, n: u32) -> dreamvm_term::Ref {
        scheduler
            .vm_identity_domain()
            .mint_ref_words(&[n])
            .expect("valid test reference")
    }

    fn new_test_scheduler() -> Scheduler {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_bif_erlang::BifTable;
        Scheduler::new(AtomTable::default(), BifTable::new())
    }

    /// Activate one test's own local distribution identity.
    ///
    /// The live node/creation registry behind `NodeIdentityReservation` is
    /// process-global, and `cargo test` runs this module's tests as threads in
    /// one process. Two tests reserving the same pair therefore collide, so
    /// every test names its own node rather than sharing one and serialising.
    fn activate_test_identity(scheduler: &Scheduler, node: &str, creation: u32) {
        let token = scheduler
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .expect("reserve test distribution incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid test node name"),
            creation,
        )
        .expect("reserve test wire identity");
        scheduler
            .vm_identity_domain()
            .activate_distribution(&token, &mut reservation)
            .expect("activate test distribution identity");
    }

    fn lower_monitor_failure_probe(bytes: &[u8]) -> dreamvm_ir::DreamModule {
        use dreamvm_ir::lower;

        let repr = dreamvm_loader::parse_beam(bytes).expect("parse monitor probe");
        lower(&repr, &dreamvm_bif_erlang::BifTable::new()).expect("lower monitor probe")
    }

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid test atom"))
    }

    fn tuple_elements(term: &Term) -> &[Term] {
        let dreamvm_term::ReprView::Tuple(elements) = term.view() else {
            panic!("expected tuple, got {term:?}");
        };
        elements
    }

    async fn monitor_establishment_failure_probe(bytes: &[u8], local_node: &str, alias_mode: &str) {
        use dreamvm_process::SpawnOpts;
        use dreamvm_sched::EntryPoint;
        use dreamvm_term::ReprView;

        let mut scheduler = new_test_scheduler();
        dreamvm_bif_erlang::lifecycle::seed_live_node(&scheduler.vm_registries(), local_node);
        dreamvm_bif_erlang::lifecycle::seed_node_alive(&scheduler.vm_registries(), true);
        scheduler
            .set_dynamic_node_name_key(true)
            .expect("test scheduler publishes dynamic node mode");
        activate_test_identity(&scheduler, local_node, 0);
        let module = lower_monitor_failure_probe(bytes);
        let parent = scheduler.test_admit_resident(SpawnOpts::default());
        let run = scheduler.atom_table().intern("run").expect("run atom");
        let watcher = scheduler.spawn(
            module,
            EntryPoint {
                function: run,
                args: vec![
                    Term::pid(parent.clone()),
                    atom("missing_worker"),
                    atom("peer@host"),
                    atom(alias_mode),
                ],
            },
            SpawnOpts::default(),
        );

        for _ in 0..64 {
            let _ = scheduler.run_one();
        }
        let ready = scheduler
            .test_with_resident(&parent, |process| process.inbox.peek_all())
            .expect("parent alive");
        assert_eq!(ready.len(), 1, "probe must announce one monitor ref");
        let ready = tuple_elements(&ready[0]);
        assert!(matches!(ready[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ready"));
        assert!(matches!(ready[1].view(), ReprView::Pid(p) if p == &watcher));
        let ReprView::Ref(reference) = ready[2].view() else {
            panic!("ready message must carry the monitor ref");
        };
        let reference = reference.clone();
        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.resolve_alias(&reference)),
            Some(watcher.clone()),
            "monitor/3 alias must be live before the DOWN"
        );

        let mut node = DreamNode::start(
            NodeName::parse(local_node).unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
        )
        .expect("construct disconnected node");
        flush_pending_dist_monitors(&mut node, &mut scheduler).await;
        flush_pending_dist_monitors(&mut node, &mut scheduler).await;

        // Failure completion uses the distribution-event path before touching
        // process state. A foreign owner is forwarded through its inbox; this
        // primary-owned probe verifies the resulting DOWN and alias semantics.
        for _ in 0..64 {
            let _ = scheduler.run_one();
            if scheduler
                .test_with_resident(&parent, |process| process.inbox.message_len())
                .expect("parent alive")
                == 2
            {
                break;
            }
        }
        let messages = scheduler
            .test_with_resident(&parent, |process| process.inbox.peek_all())
            .expect("parent alive");
        assert_eq!(messages.len(), 2, "ready plus exactly one completion");
        let done = tuple_elements(&messages[1]);
        assert!(matches!(done[0].view(), ReprView::Atom(a) if a.atom().as_str() == "done"));
        assert!(matches!(done[1].view(), ReprView::Ref(r) if r == &reference));
        let down = tuple_elements(&done[2]);
        assert_eq!(down.len(), 5);
        assert!(
            matches!(down[0].view(), ReprView::Atom(a) if a.atom().as_str() == "monitor_failed")
        );
        assert!(matches!(down[1].view(), ReprView::Ref(r) if r == &reference));
        assert!(matches!(down[2].view(), ReprView::Atom(a) if a.atom().as_str() == "process"));
        let object = tuple_elements(&down[3]);
        assert!(
            matches!(object[0].view(), ReprView::Atom(a) if a.atom().as_str() == "missing_worker")
        );
        assert!(matches!(object[1].view(), ReprView::Atom(a) if a.atom().as_str() == "peer@host"));
        assert!(matches!(down[4].view(), ReprView::Atom(a) if a.atom().as_str() == "noconnection"));

        let expected_alias_result = if alias_mode == "explicit_unalias" {
            "survived"
        } else {
            "rejected"
        };
        assert!(
            matches!(done[3].view(), ReprView::Atom(a) if a.atom().as_str() == expected_alias_result),
            "{alias_mode} alias result must be {expected_alias_result}; done={:?}",
            messages[1]
        );

        let exact_reference = reference.clone();
        let (monitor_absent, alias_monitor_absent) = scheduler
            .test_with_resident(&watcher, |process| {
                let rare = process.rare_opt().expect("monitor state allocated");
                (
                    !rare.monitors_out.contains_key(&exact_reference),
                    !rare.alias_monitors_out.contains_key(&exact_reference),
                )
            })
            .expect("probe waits for stop after reporting");
        assert!(monitor_absent);
        assert!(alias_monitor_absent);
        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.resolve_alias(&reference)),
            (alias_mode == "explicit_unalias").then_some(watcher),
            "only explicit_unalias survives the DOWN"
        );
    }

    #[tokio::test]
    async fn failed_remote_name_monitor_uses_the_canonical_down_signal_path() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("dist_monitor_failure_probe");
        monitor_establishment_failure_probe(bytes, "driver-demonitor@identity.test", "demonitor")
            .await;
        monitor_establishment_failure_probe(
            bytes,
            "driver-unalias@identity.test",
            "explicit_unalias",
        )
        .await;
    }

    #[tokio::test]
    async fn failed_remote_link_returns_noconnection_through_the_inbox() {
        use dreamvm_process::{PendingDistLink, ProcessStatus, SpawnOpts, signal_queue::Signal};

        let mut scheduler = new_test_scheduler();
        activate_test_identity(&scheduler, "driver-link@identity.test", 0);
        let linker = scheduler.test_admit_resident(SpawnOpts::default());
        let remote = DreamPid::external(erly_symbols::Pid::new(
            "peer@host".parse().unwrap(),
            9,
            0,
            1,
        ));
        scheduler
            .test_with_resident_mut_rescheduled(&linker, |process| {
                process.status = ProcessStatus::Suspended;
                process.flags.trap_exit = true;
                process.rare_mut().links.insert(remote.clone());
            })
            .unwrap();
        scheduler.test_with_resident_ops(|residents| {
            residents.queue_dist_link(PendingDistLink {
                target_node: NodeName::parse("peer@host").unwrap(),
                local: linker.clone(),
                remote: remote.clone(),
            });
        });

        let mut node = DreamNode::start(
            NodeName::parse("driver-link@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
        )
        .expect("construct disconnected node");
        flush_pending_dist_links(&mut node, &mut scheduler).await;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = scheduler.run_one();

        let signals = scheduler
            .test_with_resident(&linker, |process| {
                process.inbox.signal_iter().cloned().collect::<Vec<_>>()
            })
            .expect("trap-exit linker remains alive");
        assert!(
            signals.iter().any(|signal| {
                matches!(signal,
                Signal::Exit {
                    from,
                    reason: dreamvm_process::ExitReason::Abnormal(reason),
                    link_exit: true,
                    ..
                } if from == &remote
                    && reason.as_atom().is_some_and(|atom| atom.atom().as_str() == "noconnection"))
            }),
            "failed link signals: {signals:?}"
        );
    }

    #[tokio::test]
    async fn reverse_exit_admission_restores_current_and_suffix_in_fifo() {
        use dreamvm_process::{ExitReason, SpawnOpts};

        let mut scheduler = new_test_scheduler();
        activate_test_identity(&scheduler, "driver-exit-retry@identity.test", 0);
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler.terminate_process(&first, ExitReason::Normal);
        scheduler.terminate_process(&second, ExitReason::Normal);

        let pending = scheduler.dist_outbox().take_link_exits();
        assert_eq!(pending.len(), 2);
        let mut node = DreamNode::start(
            NodeName::parse("driver-exit-retry@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
        )
        .expect("construct reverse-exit retry node");
        DreamNode::reject_next_reverse_exit_fanout_admission();
        let inbox = scheduler.dist_inbox_sender();
        let pending = flush_dist_link_exits(&mut node, pending, &inbox)
            .await
            .expect("capacity rejection returns the exact unattempted drain");
        assert_eq!(pending.len(), 2);
        assert!(scheduler.dist_outbox().restore_link_exits(pending).is_ok());

        let mut restored = scheduler.dist_outbox().take_link_exits();
        assert_eq!(restored.next().unwrap().pid, first);
        assert_eq!(restored.next().unwrap().pid, second);
        assert!(restored.next().is_none());
    }

    /// The regression for the `erpc:multicall` noconnection hang:
    /// a `spawn_request` whose recorded `reply_state` carries a CUSTOM
    /// `reply_tag` (a per-call ref `T`, exactly the erpc multicall shape) must
    /// synthesise `{T, Ref, error, noconnection}`, using `T` as the message
    /// tag. Before the fix this delivered `{spawn_reply, Ref, error,
    /// noconnection}` and the collection receive matching `{T, ReqId, ...}`
    /// never fired -- the hang.
    #[test]
    fn noconnection_spawn_reply_uses_custom_reply_tag() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_term::{ReprView, Term};

        let mut scheduler = new_test_scheduler();
        let requester = scheduler.test_admit_resident(Default::default());

        let spawn_ref = test_ref(&scheduler, 7);
        // The custom reply tag `T` -- a distinct ref, as erpc multicall uses.
        let custom_tag_ref = test_ref(&scheduler, 42);
        let custom_tag = Term::reference(custom_tag_ref.clone());

        // The `{reply, error_only}` + `{reply_tag, T}` + `{monitor, [{tag, T}]}`
        // erpc multicall config: NO_SMSG set (suppress success), the error reply
        // (which the noconnection synthesis IS) still delivered, custom tag `T`.
        scheduler.test_with_resident_ops(|residents| {
            residents.record_dist_spawn_reply_state(
                &requester,
                spawn_ref.clone(),
                DistSpawnReplyState {
                    peer_node: NodeName::parse("peer@host").unwrap(),
                    reply_tag: dreamvm_term::OffHeapTerm::detach(&custom_tag),
                    no_smsg: true,
                    no_emsg: false,
                    link: false,
                    monitor: true,
                    monitor_tag: Some(dreamvm_term::OffHeapTerm::detach(&custom_tag)),
                },
            )
        });

        deliver_noconnection_spawn_reply(requester.clone(), spawn_ref.clone(), &mut scheduler);
        let _ = scheduler.run_one();

        // Exactly one message is delivered: `{T, SpawnRef, error, noconnection}`.
        let msgs = scheduler
            .test_with_resident(&requester, |process| process.inbox.peek_all())
            .expect("requester alive");
        assert_eq!(
            msgs.len(),
            1,
            "exactly one noconnection spawn-reply must be delivered (the multicall \
             collection receive blocks forever without it)"
        );

        let ReprView::Tuple(elems) = msgs[0].view() else {
            panic!("expected a 4-tuple spawn reply, got {:?}", msgs[0]);
        };
        assert_eq!(elems.len(), 4, "spawn reply is a 4-tuple");

        // Element 0 must be the custom reply tag `T` (a reference), not the
        // default `spawn_reply` atom.
        match elems[0].view() {
            ReprView::Ref(r) => assert_eq!(
                r, &custom_tag_ref,
                "reply tag must be the recorded custom reply_tag T"
            ),
            other => panic!("reply tag must be the custom reference T, got {other:?}"),
        }
        // Element 1: the spawn ref.
        match elems[1].view() {
            ReprView::Ref(r) => {
                assert_eq!(r, &spawn_ref, "element 1 is the spawn ref")
            }
            other => panic!("element 1 must be the spawn ref, got {other:?}"),
        }
        // Element 2 == `error`, element 3 == `noconnection`.
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
            "element 2 must be the `error` atom"
        );
        assert!(
            matches!(elems[3].view(), ReprView::Atom(a) if a.atom().as_str() == "noconnection"),
            "element 3 must be the `noconnection` atom"
        );

        // The reply state must be consumed (the noconnection synthesis resolves
        // the request, the same as the inbound SpawnReply handler's `remove`).
        assert!(
            scheduler
                .test_with_resident(&requester, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.dist_spawn_reply_state.contains_key(&spawn_ref))
                })
                .expect("requester alive"),
            "the reply state must be removed once the request resolves"
        );
    }

    /// Every sent request has process-owned state. Without it a synthesized
    /// reply is stale and must be dropped.
    #[test]
    fn noconnection_spawn_reply_without_state_is_dropped() {
        let mut scheduler = new_test_scheduler();
        let requester = scheduler.test_admit_resident(Default::default());
        let spawn_ref = test_ref(&scheduler, 11);

        deliver_noconnection_spawn_reply(requester.clone(), spawn_ref.clone(), &mut scheduler);
        let _ = scheduler.run_one();

        assert!(
            scheduler
                .test_with_resident(&requester, |process| process.inbox.message_is_empty())
                .expect("requester alive")
        );
    }

    /// `SPAWN_NO_EMSG` (`{reply, success_only}` / `{reply, no}`) suppresses the
    /// error reply entirely -- OTP `send_error:` is gated on
    /// `!(monitor_oflags & ERTS_ML_FLG_SPAWN_NO_EMSG)`. No message must land.
    #[test]
    fn noconnection_spawn_reply_honours_no_emsg_suppression() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_term::Term;

        let mut scheduler = new_test_scheduler();
        let requester = scheduler.test_admit_resident(Default::default());
        let spawn_ref = test_ref(&scheduler, 13);
        let tag = Term::reference(test_ref(&scheduler, 99));

        scheduler.test_with_resident_ops(|residents| {
            residents.record_dist_spawn_reply_state(
                &requester,
                spawn_ref.clone(),
                DistSpawnReplyState {
                    peer_node: NodeName::parse("peer@host").unwrap(),
                    reply_tag: dreamvm_term::OffHeapTerm::detach(&tag),
                    no_smsg: false,
                    no_emsg: true, // success_only: suppress the error reply
                    link: false,
                    monitor: false,
                    monitor_tag: None,
                },
            )
        });

        deliver_noconnection_spawn_reply(requester.clone(), spawn_ref.clone(), &mut scheduler);
        let _ = scheduler.run_one();

        assert!(
            scheduler
                .test_with_resident(&requester, |process| process.inbox.message_is_empty())
                .expect("requester alive"),
            "SPAWN_NO_EMSG must suppress the noconnection error reply entirely"
        );
        // The state is still consumed (the request resolved, just silently).
        assert!(
            scheduler
                .test_with_resident(&requester, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.dist_spawn_reply_state.contains_key(&spawn_ref))
                })
                .expect("requester alive"),
            "reply state consumed even when the reply is suppressed"
        );
    }

    #[tokio::test]
    async fn spawn_reply_bind_after_disconnect_queues_local_noconnection_exit() {
        use std::sync::Arc;

        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::{DistSpawnLinkOutcome, PendingDistSpawnLink};
        use dreamvm_process::{ExitReason, signal_queue::Signal};

        let mut scheduler = new_test_scheduler();
        let requester = scheduler.test_admit_resident(Default::default());
        let child = DreamPid::external(erly_symbols::Pid::new(
            "peer@host".parse().unwrap(),
            90,
            0,
            0,
        ));
        scheduler
            .test_with_resident_mut_rescheduled(&requester, |process| {
                process.status = dreamvm_process::ProcessStatus::Suspended;
                process.rare_mut().links.insert(child.clone());
            })
            .unwrap();
        scheduler.test_queue_dist_spawn_link(PendingDistSpawnLink {
            peer_node: NodeName::parse("peer@host").unwrap(),
            requester: requester.clone(),
            child: child.clone(),
            outcome: DistSpawnLinkOutcome::Bind,
        });
        let mut node = DreamNode::start(
            NodeName::parse("dream@host").unwrap(),
            "cookie",
            Arc::new(AtomTable::default()),
        )
        .unwrap();

        flush_pending_dist_spawn_links(&mut node, &mut scheduler).await;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = scheduler.run_one();

        let signal = scheduler
            .test_with_resident_mut_preserving_membership(&requester, |process| {
                process.next_signal()
            })
            .flatten()
            .expect("bind failure must resolve the local link");
        assert!(matches!(
            signal,
            Signal::Exit {
                from,
                reason: ExitReason::Abnormal(reason),
                link_exit: true,
                ..
            } if from == child
                && matches!(reason.view(), dreamvm_term::ReprView::Atom(atom)
                    if atom.atom().as_str() == "noconnection")
        ));
    }
}
