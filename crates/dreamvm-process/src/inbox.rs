//! The arrival-ordered inbound queue for a process.
//!
//! [`Inbox`] keeps messages and ordinary process signals in one [`VecDeque`],
//! matching OTP's causal ordering. When a signal becomes an `EXIT` or `DOWN`
//! message, it is converted at its original queue position. Sequence-trace
//! tokens travel in the same [`InboxEntry::Message`] as their message.
//!
//! Direct kill signals have higher priority in OTP, so they use a small
//! separate queue that is drained first. Message terms stored in the receiving
//! process heap are exposed through [`Inbox::visit_roots_mut`] for copying GC.
//! Under the migration kernel, accepted signal terms are resident words in the
//! same root inventory. Cross-owner staged signals instead retain move-only
//! detached owners until destination installation.

use std::collections::VecDeque;
#[cfg(feature = "term-heap-kernel-migration")]
use std::num::NonZeroU64;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::Condvar;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_gc::{
    ProcessDetachedMessageRootBatch, ProcessRegionFragmentInstallPreparationFailure,
    ProcessRegionOwnedTermCohortInstallPreparationFailure,
    ProcessRegionOwnedTermImportBatchInstallPreparationFailure,
    ProcessRegionOwnedTermTermBuildPreparationFailure, ProcessRegionRootAdmission,
    ProcessTermScope, Rootset,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{OwnedBatchDrain, OwnedBatchQueue, PreparedOwnedBatch};
use dreamvm_term::Ref;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    ExecutionWord, OwnedTerm, OwnedTermCohort, PreparedTermBuildPlan,
    RegionSetFragmentInstallFailure, RegionSetTermBuildRejection, SchedulerTermLease,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_mailbox::{RecvResult, SweepAction, SweepRemoval};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::process::{MsgToken, SeqTraceToken};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::signal_queue::SignalExecutionRootKind;
use crate::signal_queue::{
    MonitorObject, Signal, SystemTaskKind, has_pending_observable_exit_over,
    has_pending_trap_interrupt_exit_over, is_high_priority, pending_fatal_exit_over,
};
use crate::signals::ExitReason;

/// The outcome of a native selective-receive scan ([`Inbox::take_matching`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub enum TakeMatching {
    /// A message matched a watched ref at its fixed reply position and was
    /// removed from the inbox together with the seq-trace token carried by that
    /// exact message entry.
    Matched {
        /// The consumed message term.
        term: Term,
        /// The three-state seq-trace token carried by this message entry.
        token: MsgToken,
    },
    /// No message matched. `new_watermark` is the scan's end -- the steady-state
    /// next scan starts here (unless the removals counter moved).
    NoMatch {
        /// Physical index the next scan should start from in steady state.
        new_watermark: usize,
    },
}

/// Ref-equality shape-probe for [`Inbox::take_matching`].
///
/// Matches a message term against the watched refs at the fixed OTP reply
/// positions: element 0 of a 2-tuple (`{Ref, Reply}` -- gen_call's reply), and
/// element 1 of a 3-or-more-tuple (`{'DOWN', Ref, ..}` -- a monitor DOWN;
/// `{timeout, Ref, Msg}` -- a `start_timer` timeout). Anything else never
/// matches. No user predicate runs here.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn mailbox_await_ref_match(term: &Term, refs: &[Ref]) -> bool {
    let ReprView::Tuple(elems) = term.view() else {
        return false;
    };
    let pos = match elems.len() {
        2 => 0,
        n if n >= 3 => 1,
        _ => return false,
    };
    match elems[pos].view() {
        ReprView::Ref(r) => refs.contains(r),
        // OTP 24+ gen calls use `[alias | Ref]` as the reply tag. The alias
        // itself is still the watched ref; the list head only tells the
        // receiver how the route was established.
        ReprView::Cons(head, tail) if matches!(head.view(), ReprView::Atom(a) if a.atom().as_str() == "alias") =>
        {
            matches!(tail.view(), ReprView::Ref(r) if refs.contains(r))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// InboxEntry
// ---------------------------------------------------------------------------

/// One slot in the unified arrival-ordered inbox.
///
/// `Signal` is boxed so the enum stays small: the overwhelmingly common
/// `Message` variant is a tag + an 8-byte [`Term`] + a thin token pointer,
/// keeping the message-dominated hot path's per-element footprint at parity
/// with the prior `VecDeque<Term>` mailbox. Signals are rare, so the extra box
/// per signal is noise.
#[derive(Debug)]
pub enum InboxEntry {
    /// A plain message delivered by `send`, with its optional seq_trace token.
    ///
    /// The token is boxed (and `None` for almost every message) for the same
    /// fan-out reason the prior parallel `mailbox_tokens` queue boxed it: a
    /// `None` slot is a single null pointer.
    Message {
        /// The message term (arrival order; what `receive` scans).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        term: Term,
        /// The process-heap word (arrival order; what `receive` scans).
        #[cfg(feature = "term-heap-kernel-migration")]
        term: ExecutionWord,
        /// The three-state seq_trace token attached at send time
        /// (`am_undefined` / `NIL` / tuple -- see [`MsgToken`]).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        token: MsgToken,
        /// The resident three-state token. Its live label, when present, is a
        /// word in the same process heap as `term`.
        #[cfg(feature = "term-heap-kernel-migration")]
        token: ResidentInboxMsgToken,
        /// `true` when this message was delivered while the receiver was in
        /// `message_queue_data => off_heap` mode, so
        /// `Process::copy_message_home`
        /// copied it into a heap-independent off-heap fragment
        /// (`Arena::off_heap` `Box`/`Arc`-RAII cells) rather than the receiver's
        /// young `Region`. [`Inbox::visit_roots_mut`] skips these entries so the
        /// receiver's copying GC never scans them -- the OTP off-heap
        /// message-queue benefit (`erl_message.c`: off-heap fragments are not in
        /// `setup_rootset`, so a high-mailbox process pays no GC-scan cost for
        /// its queued messages). The marker is PER-MESSAGE, not per-process:
        /// a message delivered while the flag was `on_heap` stays a young-region
        /// GC root (`false`) even after the process later switches to `off_heap`,
        /// so a runtime flag switch can never orphan an on-heap message into the
        /// bulk-reclaimed from-space (the moving-collector-frees-cells hazard).
        /// Always `false` under the flip-OFF (`--no-default-features`) reference
        /// collector, where there is no moving young region, so the rootset is
        /// byte-identical there.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        off_heap: bool,
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal(Box<Signal>),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[inline]
fn message_gc_root_count(token: &MsgToken, off_heap: bool) -> usize {
    if off_heap {
        0
    } else {
        1 + usize::from(matches!(token, MsgToken::Token(_)))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[inline]
fn message_gc_root_count(token: &ResidentInboxMsgToken) -> usize {
    1 + usize::from(matches!(token, ResidentInboxMsgToken::Token(_)))
}

/// Scalar state of one live sequential-trace token stored beside a mailbox
/// message.
///
/// The arbitrary label is deliberately absent. The owner-scoped heap install
/// fills that label into the publication candidate's second word slot. This
/// metadata cannot manufacture a resident value or inspect an installed word.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceMetadata {
    serial_prev: i64,
    serial_curr: i64,
    send: bool,
    recv: bool,
    print: bool,
    timestamp: bool,
    monotonic_timestamp: bool,
    strict_monotonic_timestamp: bool,
    sender: Option<dreamvm_term::Pid>,
}

/// Scalar portion of a sequence-trace token awaiting mailbox publication.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct InboxSeqTraceTokenMetadata {
    serial_prev: i64,
    serial_curr: i64,
    send: bool,
    recv: bool,
    print: bool,
    timestamp: bool,
    monotonic_timestamp: bool,
    strict_monotonic_timestamp: bool,
    sender: Option<dreamvm_term::Pid>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl InboxSeqTraceTokenMetadata {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        serial_prev: i64,
        serial_curr: i64,
        send: bool,
        recv: bool,
        print: bool,
        timestamp: bool,
        monotonic_timestamp: bool,
        strict_monotonic_timestamp: bool,
        sender: Option<dreamvm_term::Pid>,
    ) -> Self {
        Self {
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        }
    }

    fn into_resident(self, label: ExecutionWord) -> ResidentSeqTraceToken {
        ResidentSeqTraceToken {
            label,
            metadata: ResidentSeqTraceMetadata {
                serial_prev: self.serial_prev,
                serial_curr: self.serial_curr,
                send: self.send,
                recv: self.recv,
                print: self.print,
                timestamp: self.timestamp,
                monotonic_timestamp: self.monotonic_timestamp,
                strict_monotonic_timestamp: self.strict_monotonic_timestamp,
                sender: self.sender,
            },
        }
    }
}

/// Exact sequence-token purpose for a scheduler-owned mailbox insertion.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageTokenPurpose {
    Preserve,
    Reset,
    Install(InboxSeqTraceTokenMetadata),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSeqTraceMetadata {
    pub(crate) fn snapshot(token: &ResidentSeqTraceToken) -> Self {
        let Self {
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = &token.metadata;
        Self {
            serial_prev: *serial_prev,
            serial_curr: *serial_curr,
            send: *send,
            recv: *recv,
            print: *print,
            timestamp: *timestamp,
            monotonic_timestamp: *monotonic_timestamp,
            strict_monotonic_timestamp: *strict_monotonic_timestamp,
            sender: sender.clone(),
        }
    }

    pub(crate) fn retain_scalar_contract(&self) {
        let Self {
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = self;
        let _: &i64 = serial_prev;
        let _: &i64 = serial_curr;
        let _: &bool = send;
        let _: &bool = recv;
        let _: &bool = print;
        let _: &bool = timestamp;
        let _: &bool = monotonic_timestamp;
        let _: &bool = strict_monotonic_timestamp;
        let _: &Option<dreamvm_term::Pid> = sender;
    }

    fn into_wire_parts(self, owner: dreamvm_term::Pid) -> (i64, i64, dreamvm_term::Pid, i64) {
        let ts_bits = if self.timestamp {
            0x08
        } else if self.strict_monotonic_timestamp {
            0x10
        } else if self.monotonic_timestamp {
            0x20
        } else {
            0
        };
        let flags = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        (
            flags,
            self.serial_curr,
            self.sender.unwrap_or(owner),
            self.serial_prev,
        )
    }

    pub(crate) fn selected_introspect_parts(
        &self,
        owner: dreamvm_term::Pid,
    ) -> (i64, i64, dreamvm_term::Pid, i64) {
        Self::snapshot_parts(self, owner)
    }

    fn snapshot_parts(
        metadata: &Self,
        owner: dreamvm_term::Pid,
    ) -> (i64, i64, dreamvm_term::Pid, i64) {
        Self::snapshot_from_metadata(metadata).into_wire_parts(owner)
    }

    fn snapshot_from_metadata(metadata: &Self) -> Self {
        Self {
            serial_prev: metadata.serial_prev,
            serial_curr: metadata.serial_curr,
            send: metadata.send,
            recv: metadata.recv,
            print: metadata.print,
            timestamp: metadata.timestamp,
            monotonic_timestamp: metadata.monotonic_timestamp,
            strict_monotonic_timestamp: metadata.strict_monotonic_timestamp,
            sender: metadata.sender.clone(),
        }
    }
}

/// Move-only selected sequential-trace token awaiting wire conversion.
///
/// The arbitrary label remains an owned term. Distribution consumes it beside
/// these scalar fields and builds the canonical five-tuple at the connection;
/// no source resident tuple or legacy term is manufactured.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct OwnedSeqTraceToken {
    label: OwnedTerm,
    metadata: ResidentSeqTraceMetadata,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedSeqTraceToken {
    pub(crate) fn new(label: OwnedTerm, metadata: ResidentSeqTraceMetadata) -> Self {
        Self { label, metadata }
    }

    /// Build a deterministic selected wire token for cross-crate fixtures.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn fixture(
        label: OwnedTerm,
        serial_prev: i64,
        serial_curr: i64,
        sender: Option<dreamvm_term::Pid>,
        send: bool,
    ) -> Self {
        Self {
            label,
            metadata: ResidentSeqTraceMetadata {
                serial_prev,
                serial_curr,
                sender,
                send,
                recv: false,
                print: false,
                timestamp: false,
                monotonic_timestamp: false,
                strict_monotonic_timestamp: false,
            },
        }
    }

    /// Consume the exact wire roles without exposing the owned label graph.
    #[doc(hidden)]
    pub fn into_wire_parts(
        self,
        owner: dreamvm_term::Pid,
    ) -> (OwnedTerm, i64, i64, dreamvm_term::Pid, i64) {
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_wire_parts(owner);
        (label, flags, serial, sender, last_count)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceToken {
    pub(crate) label: ExecutionWord,
    pub(crate) metadata: ResidentSeqTraceMetadata,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSeqTraceToken {
    pub(crate) fn prepared_for_send(
        &self,
        sender: dreamvm_term::Pid,
        clock: i64,
        lastcnt: i64,
    ) -> Self {
        let mut prepared = Self {
            label: self.label,
            metadata: ResidentSeqTraceMetadata::snapshot(self),
        };
        prepared.advance_for_send(sender, clock, lastcnt);
        prepared
    }

    pub(crate) fn advance_for_send(&mut self, sender: dreamvm_term::Pid, clock: i64, lastcnt: i64) {
        self.metadata.serial_curr = clock;
        self.metadata.serial_prev = lastcnt;
        self.metadata.sender = Some(sender);
    }

    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, ResidentSeqTraceMetadata) {
        (self.label, ResidentSeqTraceMetadata::snapshot(self))
    }

    #[cfg(test)]
    pub(crate) fn fixture(label: ExecutionWord, serial_prev: i64, serial_curr: i64) -> Self {
        Self {
            label,
            metadata: ResidentSeqTraceMetadata {
                serial_prev,
                serial_curr,
                send: true,
                recv: false,
                print: false,
                timestamp: false,
                monotonic_timestamp: false,
                strict_monotonic_timestamp: false,
                sender: None,
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn serial_pair(&self) -> (i64, i64) {
        (self.metadata.serial_prev, self.metadata.serial_curr)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxMsgToken {
    Undefined,
    Nil,
    Token(ResidentSeqTraceToken),
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
pub(crate) enum ResidentMessageTokenIntent {
    Preserve,
    Reset,
    User,
}

/// One detached mailbox payload, its optional live sequential-trace label, and
/// the scalar token state that interprets that exact label.
///
/// This move-only plan is the sole migration staging shape. Construction
/// consumes the complete source batch and token together, so no caller can
/// manufacture an independent live-label bit or retain the old label owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a staged resident message must stage, publish, or retire"]
pub struct ResidentStagedMessage {
    cohort: dreamvm_term::RegionSetDetachedMailboxCohort,
    token: ResidentStagedSeqTrace,
    priority: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub(crate) enum ResidentStagedSeqTrace {
    Preserve,
    Reset,
    Live(ResidentSeqTraceMetadata),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentStagedMessage {
    /// Couple one source-detached payload batch to its exact scalar token state.
    ///
    /// # Panics
    ///
    /// Panics if the source detacher and token disagree about whether a live
    /// label role exists. That mismatch is an internal producer invariant.
    #[must_use]
    #[doc(hidden)]
    pub(crate) fn from_exact_current_source(
        batch: ProcessDetachedMessageRootBatch,
        token: ResidentStagedSeqTrace,
        priority: bool,
    ) -> Self {
        let cohort = batch.into_mailbox();
        assert_eq!(
            cohort.has_live_label(),
            matches!(token, ResidentStagedSeqTrace::Live(_)),
            "one staged resident message couples its exact payload, label, and token metadata"
        );
        Self {
            cohort,
            token,
            priority,
        }
    }

    fn root_count(&self) -> usize {
        1 + usize::from(matches!(self.token, ResidentStagedSeqTrace::Live(_)))
    }
}

/// Exact term-bearing recipe for one process-local resident signal.
///
/// The recipe owns one same-backing cohort in semantic role order. It carries
/// no resident word and cannot publish itself. The destination inbox converts
/// it into an allocation-complete [`PreparedResidentSignalPublication`]; the
/// scheduler must then supply the exact ProcessTermScope and complete
/// RootInventory transaction before publication becomes possible.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a resident signal recipe must prepare, stage, or retire"]
pub struct ResidentSignalPublicationRecipe {
    roots: Option<ResidentSignalOwnedRoots>,
    kind: ResidentSignalRecipeKind,
}

/// Destination-built reply for one completed or failed system task.
///
/// The opaque request identifier remains an immutable owner until the
/// requester's scheduler installs the complete `{Tag, Id, Result}` tuple in
/// that requester's process heap. The recipe carries no resident word and can
/// be restored intact while holder inventory or root scratch is unavailable.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a system-task reply recipe must prepare, stage, or retire"]
pub struct ResidentSystemTaskReplyRecipe {
    request_id: OwnedTerm,
    tag: erly_symbols::Atom,
    result: bool,
}

/// Destination-built process-exit trace message.
///
/// The exact selected owner-exit reason remains an immutable named owner until
/// the tracer scheduler installs `{trace, Tracee, exit, Reason}` (or its
/// timestamped `trace_ts` form) in the tracer's process heap. The recipe never
/// carries a raw source-heap word.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "an exit-trace recipe must prepare, stage, or retire"]
pub struct ResidentExitTraceRecipe {
    reason: OwnedTerm,
    tracee: dreamvm_term::Pid,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Debug for ResidentExitTraceRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentExitTraceRecipe")
            .field("tracee", &self.tracee)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Failure to prebuild one selected process-exit trace recipe.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentExitTraceRecipeFailure {
    reason: OwnedTerm,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentExitTracePlanPreparationFailure {
    Retry(ResidentExitTraceRecipe),
    Fatal(ResidentExitTraceRecipe),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentExitTracePublicationPreparationFailure {
    Retry(ResidentExitTraceRecipe),
    Fatal(ResidentExitTraceRecipe),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentExitTraceRecipeFailure {
    /// Recover the exact unconsumed trace reason.
    #[doc(hidden)]
    pub fn into_reason(self) -> OwnedTerm {
        self.reason
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentExitTraceRecipe {
    /// Bind one exact selected reason to its destination-built exit event.
    #[doc(hidden)]
    pub fn new(
        reason: OwnedTerm,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            reason,
            tracee,
            timestamp,
        }
    }

    fn into_reason(self) -> OwnedTerm {
        self.reason
    }

    fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            dreamvm_term::Pid,
            dreamvm_trace::message::TraceTimestampSnapshot,
        ),
        ResidentExitTracePlanPreparationFailure,
    > {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let tracee = self.tracee.clone();
        let timestamp = self.timestamp;
        let plan_tracee = tracee.clone();
        let plan = match PreparedTermBuildPlan::build(1, move |builder, roots| {
            let tag = builder.atom(erly_symbols::Atom::known(
                if matches!(timestamp, TraceTimestampSnapshot::None) {
                    "trace"
                } else {
                    "trace_ts"
                },
            ))?;
            let tracee = builder.pid(plan_tracee)?;
            let exit = builder.atom(erly_symbols::Atom::known("exit"))?;
            let reason = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let event = match timestamp {
                TraceTimestampSnapshot::None => builder.tuple(&[tag, tracee, exit, reason])?,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    builder.tuple(&[tag, tracee, exit, reason, timestamp])?
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    builder.tuple(&[tag, tracee, exit, reason, timestamp])?
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    builder.tuple(&[tag, tracee, exit, reason, timestamp])?
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentExitTracePlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentExitTracePlanPreparationFailure::Fatal(self)),
        };
        let mut reasons = Vec::new();
        if reasons.try_reserve_exact(1).is_err() {
            return Err(ResidentExitTracePlanPreparationFailure::Retry(self));
        }
        reasons.push(self.reason);
        Ok((reasons, plan, tracee, timestamp))
    }

    fn from_prepared_parts(
        reason: Vec<OwnedTerm>,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut reasons = reason.into_iter();
        let reason = reasons
            .next()
            .expect("one exit trace retains one selected reason");
        debug_assert!(reasons.next().is_none());
        Self {
            reason,
            tracee,
            timestamp,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Debug for ResidentSystemTaskReplyRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSystemTaskReplyRecipe")
            .field("tag", &self.tag)
            .field("result", &self.result)
            .finish_non_exhaustive()
    }
}

/// Failure to prebuild one selected system-task reply recipe.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentSystemTaskReplyRecipeFailure {
    request_id: OwnedTerm,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentSystemTaskReplyPlanPreparationFailure {
    Retry(ResidentSystemTaskReplyRecipe),
    Fatal(ResidentSystemTaskReplyRecipe),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentSystemTaskReplyPublicationPreparationFailure {
    Retry(ResidentSystemTaskReplyRecipe),
    Fatal(ResidentSystemTaskReplyRecipe),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSystemTaskReplyRecipeFailure {
    /// Recover the exact unconsumed request identifier.
    #[doc(hidden)]
    pub fn into_request_id(self) -> OwnedTerm {
        self.request_id
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSystemTaskReplyRecipe {
    /// Prepare the exact `{Tag, RequestId, Result}` destination build.
    #[doc(hidden)]
    pub fn try_new(
        request_id: OwnedTerm,
        kind: &SystemTaskKind,
        result: bool,
    ) -> Result<Self, ResidentSystemTaskReplyRecipeFailure> {
        let tag = match kind {
            SystemTaskKind::GarbageCollect { .. } => erly_symbols::Atom::known("garbage_collect"),
            SystemTaskKind::CheckProcessCode { .. } => {
                erly_symbols::Atom::known("check_process_code")
            }
        };
        Ok(Self {
            request_id,
            tag,
            result,
        })
    }

    fn into_request_id(self) -> OwnedTerm {
        self.request_id
    }

    fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            erly_symbols::Atom,
            bool,
        ),
        ResidentSystemTaskReplyPlanPreparationFailure,
    > {
        let result_atom = erly_symbols::Atom::known(if self.result { "true" } else { "false" });
        let tag = self.tag.clone();
        let plan = match PreparedTermBuildPlan::build(1, move |builder, roots| {
            let tag = builder.atom(tag)?;
            let request_id = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let result = builder.atom(result_atom)?;
            let reply = builder.tuple(&[tag, request_id, result])?;
            builder.select_result(reply)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(self));
            }
            Err(_) => {
                return Err(ResidentSystemTaskReplyPlanPreparationFailure::Fatal(self));
            }
        };
        let mut request_ids = Vec::new();
        if request_ids.try_reserve_exact(1).is_err() {
            return Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(self));
        }
        request_ids.push(self.request_id);
        Ok((request_ids, plan, self.tag, self.result))
    }

    fn from_prepared_parts(
        request_id: Vec<OwnedTerm>,
        tag: erly_symbols::Atom,
        result: bool,
    ) -> Self {
        let mut request_ids = request_id.into_iter();
        let request_id = request_ids
            .next()
            .expect("one reply preparation retains one request identifier");
        debug_assert!(request_ids.next().is_none());
        Self {
            request_id,
            tag,
            result,
        }
    }
}

/// Owned roles retained by one staged resident signal.
///
/// Ordinary producers keep the one-backing cohort law. A deferred owner-exit
/// replacement is the sole exception: it combines a newly detached reason
/// with the already frozen sequential-trace label without cloning or viewing
/// either graph. Destination installation consumes that pair through the
/// guarded multi-backing import transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum ResidentSignalOwnedRoots {
    Cohort(OwnedTermCohort),
    ExitReasonAndTrace { reason: OwnedTerm, label: OwnedTerm },
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
enum ResidentSignalExitKind {
    Normal,
    SystemLimit,
    Kill,
    Abnormal,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum ResidentSignalRecipeKind {
    Exit {
        from: dreamvm_term::Pid,
        reason: ResidentSignalExitKind,
        link_exit: bool,
        normal_kills: bool,
        trace: Option<ResidentSeqTraceMetadata>,
        priority: bool,
    },
    PortExit {
        from: dreamvm_term::Port,
        reason: ResidentSignalExitKind,
    },
    Down {
        ref_id: Ref,
        object: MonitorObject,
    },
    SystemTask {
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMessage {
        alias: Ref,
        token: ResidentStagedSeqTrace,
        priority: bool,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum PreparedSignalTarget {
    Zero {
        storage: Box<Signal>,
        signal: Signal,
    },
    One {
        storage: Box<Signal>,
        purpose: PreparedOneRootSignal,
    },
    Two {
        storage: Box<Signal>,
        purpose: PreparedTwoRootSignal,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum PreparedOneRootSignal {
    ExitReason {
        from: dreamvm_term::Pid,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    },
    ExitTrace {
        from: dreamvm_term::Pid,
        reason: PreparedScalarExitReason,
        link_exit: bool,
        normal_kills: bool,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
    PortExitReason {
        from: dreamvm_term::Port,
    },
    Down {
        ref_id: Ref,
        object: MonitorObject,
    },
    SystemTask {
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMessage {
        alias: Ref,
        token: PreparedScalarMessageToken,
        priority: bool,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum PreparedScalarExitReason {
    Normal,
    SystemLimit,
    Kill,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum PreparedScalarMessageToken {
    Preserve,
    Reset,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum PreparedTwoRootSignal {
    ExitReasonAndTrace {
        from: dreamvm_term::Pid,
        link_exit: bool,
        normal_kills: bool,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
    AliasMessageAndTrace {
        alias: Ref,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSignalTarget {
    fn storage() -> Box<Signal> {
        Box::new(Signal::DeferredMessage { id: 0 })
    }

    fn root_count(&self) -> usize {
        match self {
            Self::Zero { .. } => 0,
            Self::One { .. } => 1,
            Self::Two { .. } => 2,
        }
    }

    fn install(self, outputs: [ExecutionWord; 2]) -> Box<Signal> {
        let [first, second] = outputs;
        let storage = match self {
            Self::Zero {
                mut storage,
                signal,
            } => {
                *storage = signal;
                storage
            }
            Self::One {
                mut storage,
                purpose,
            } => {
                *storage = purpose.install(first);
                storage
            }
            Self::Two {
                mut storage,
                purpose,
            } => {
                *storage = purpose.install(first, second);
                storage
            }
        };
        storage
    }

    fn into_recipe_kind(self) -> ResidentSignalRecipeKind {
        match self {
            Self::Zero { storage: _, signal } => match signal {
                Signal::Exit {
                    from,
                    reason,
                    link_exit,
                    normal_kills,
                    trace_token: None,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    reason: match reason {
                        ExitReason::Normal => ResidentSignalExitKind::Normal,
                        ExitReason::SystemLimit => ResidentSignalExitKind::SystemLimit,
                        ExitReason::Kill => ResidentSignalExitKind::Kill,
                        ExitReason::Abnormal(_) => {
                            unreachable!("a zero-root exit cannot retain an abnormal reason")
                        }
                    },
                    link_exit,
                    normal_kills,
                    trace: None,
                    priority,
                },
                Signal::PortExit { from, reason } => ResidentSignalRecipeKind::PortExit {
                    from,
                    reason: match reason {
                        ExitReason::Normal => ResidentSignalExitKind::Normal,
                        ExitReason::SystemLimit => ResidentSignalExitKind::SystemLimit,
                        ExitReason::Kill => ResidentSignalExitKind::Kill,
                        ExitReason::Abnormal(_) => {
                            unreachable!("a zero-root port exit cannot retain an abnormal reason")
                        }
                    },
                },
                _ => unreachable!("a zero-root prepared target retains its exact scalar signal"),
            },
            Self::One {
                storage: _,
                purpose,
            } => match purpose {
                PreparedOneRootSignal::ExitReason {
                    from,
                    link_exit,
                    normal_kills,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    reason: ResidentSignalExitKind::Abnormal,
                    link_exit,
                    normal_kills,
                    trace: None,
                    priority,
                },
                PreparedOneRootSignal::ExitTrace {
                    from,
                    reason,
                    link_exit,
                    normal_kills,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    reason: match reason {
                        PreparedScalarExitReason::Normal => ResidentSignalExitKind::Normal,
                        PreparedScalarExitReason::SystemLimit => {
                            ResidentSignalExitKind::SystemLimit
                        }
                        PreparedScalarExitReason::Kill => ResidentSignalExitKind::Kill,
                    },
                    link_exit,
                    normal_kills,
                    trace: Some(metadata),
                    priority,
                },
                PreparedOneRootSignal::PortExitReason { from } => {
                    ResidentSignalRecipeKind::PortExit {
                        from,
                        reason: ResidentSignalExitKind::Abnormal,
                    }
                }
                PreparedOneRootSignal::Down { ref_id, object } => {
                    ResidentSignalRecipeKind::Down { ref_id, object }
                }
                PreparedOneRootSignal::SystemTask { requester, kind } => {
                    ResidentSignalRecipeKind::SystemTask { requester, kind }
                }
                PreparedOneRootSignal::AliasMessage {
                    alias,
                    token,
                    priority,
                } => ResidentSignalRecipeKind::AliasMessage {
                    alias,
                    token: match token {
                        PreparedScalarMessageToken::Preserve => ResidentStagedSeqTrace::Preserve,
                        PreparedScalarMessageToken::Reset => ResidentStagedSeqTrace::Reset,
                    },
                    priority,
                },
            },
            Self::Two {
                storage: _,
                purpose,
            } => match purpose {
                PreparedTwoRootSignal::ExitReasonAndTrace {
                    from,
                    link_exit,
                    normal_kills,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    reason: ResidentSignalExitKind::Abnormal,
                    link_exit,
                    normal_kills,
                    trace: Some(metadata),
                    priority,
                },
                PreparedTwoRootSignal::AliasMessageAndTrace {
                    alias,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::AliasMessage {
                    alias,
                    token: ResidentStagedSeqTrace::Live(metadata),
                    priority,
                },
            },
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedOneRootSignal {
    fn install(self, root: ExecutionWord) -> Signal {
        match self {
            Self::ExitReason {
                from,
                link_exit,
                normal_kills,
                priority,
            } => Signal::Exit {
                from,
                reason: ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    root,
                )),
                link_exit,
                normal_kills,
                trace_token: None,
                priority,
            },
            Self::ExitTrace {
                from,
                reason,
                link_exit,
                normal_kills,
                metadata,
                priority,
            } => Signal::Exit {
                from,
                reason: match reason {
                    PreparedScalarExitReason::Normal => ExitReason::Normal,
                    PreparedScalarExitReason::SystemLimit => ExitReason::SystemLimit,
                    PreparedScalarExitReason::Kill => ExitReason::Kill,
                },
                link_exit,
                normal_kills,
                trace_token: Some(ResidentSeqTraceToken {
                    label: root,
                    metadata,
                }),
                priority,
            },
            Self::PortExitReason { from } => Signal::PortExit {
                from,
                reason: ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    root,
                )),
            },
            Self::Down { ref_id, object } => Signal::Down {
                ref_id,
                object,
                reason: crate::signal_queue::ResidentSignalRoot::unpublished(root),
            },
            Self::SystemTask { requester, kind } => Signal::SystemTask {
                request_id: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                requester,
                kind: match kind {
                    StagedSystemTaskKind::GarbageCollect { mode } => {
                        SystemTaskKind::GarbageCollect { mode }
                    }
                    StagedSystemTaskKind::CheckProcessCode { module } => {
                        SystemTaskKind::CheckProcessCode { module }
                    }
                },
            },
            Self::AliasMessage {
                alias,
                token,
                priority,
            } => Signal::AliasMsg {
                alias,
                msg: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                token: match token {
                    PreparedScalarMessageToken::Preserve => ResidentInboxMsgToken::Undefined,
                    PreparedScalarMessageToken::Reset => ResidentInboxMsgToken::Nil,
                },
                priority,
            },
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedTwoRootSignal {
    fn install(self, first: ExecutionWord, second: ExecutionWord) -> Signal {
        match self {
            Self::ExitReasonAndTrace {
                from,
                link_exit,
                normal_kills,
                metadata,
                priority,
            } => Signal::Exit {
                from,
                reason: ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    first,
                )),
                link_exit,
                normal_kills,
                trace_token: Some(ResidentSeqTraceToken {
                    label: second,
                    metadata,
                }),
                priority,
            },
            Self::AliasMessageAndTrace {
                alias,
                metadata,
                priority,
            } => Signal::AliasMsg {
                alias,
                msg: crate::signal_queue::ResidentSignalRoot::unpublished(first),
                token: ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                    label: second,
                    metadata,
                }),
                priority,
            },
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSignalPublicationRecipe {
    fn exact(
        roots: Option<OwnedTermCohort>,
        expected: usize,
        kind: ResidentSignalRecipeKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let observed = roots.as_ref().map_or(0, OwnedTermCohort::len);
        let roots = roots.map(ResidentSignalOwnedRoots::Cohort);
        if observed != expected {
            return Err(ResidentSignalRecipeRejection::RootArity {
                expected,
                observed,
                draft: ResidentSignalPublicationDraft { roots, kind },
            });
        }
        Ok(Self { roots, kind })
    }

    fn exit(
        from: dreamvm_term::Pid,
        roots: Option<OwnedTermCohort>,
        reason: ResidentSignalExitKind,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = usize::from(matches!(reason, ResidentSignalExitKind::Abnormal))
            + usize::from(trace.is_some());
        Self::exact(
            roots,
            expected,
            ResidentSignalRecipeKind::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            },
        )
    }

    /// Prepare a scalar normal exit and its optional trace label.
    pub(crate) fn normal_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::Normal,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare scalar `system_limit` containment and its optional trace label.
    pub(crate) fn system_limit_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::SystemLimit,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare a scalar kill exit and its optional trace label.
    pub(crate) fn kill_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::Kill,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare an abnormal exit. Roots are ordered as reason, then optional
    /// sequential-trace label.
    pub(crate) fn abnormal_exit(
        from: dreamvm_term::Pid,
        roots: OwnedTermCohort,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            Some(roots),
            ResidentSignalExitKind::Abnormal,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    fn port_exit(
        from: dreamvm_term::Port,
        roots: Option<OwnedTermCohort>,
        reason: ResidentSignalExitKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = usize::from(matches!(reason, ResidentSignalExitKind::Abnormal));
        Self::exact(
            roots,
            expected,
            ResidentSignalRecipeKind::PortExit { from, reason },
        )
    }

    /// Prepare one scalar normal port exit.
    pub(crate) fn normal_port_exit(
        from: dreamvm_term::Port,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, None, ResidentSignalExitKind::Normal)
    }

    /// Prepare one scalar kill port exit.
    pub(crate) fn kill_port_exit(
        from: dreamvm_term::Port,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, None, ResidentSignalExitKind::Kill)
    }

    /// Prepare one abnormal port-exit reason.
    pub(crate) fn abnormal_port_exit(
        from: dreamvm_term::Port,
        roots: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, Some(roots), ResidentSignalExitKind::Abnormal)
    }

    /// Prepare one monitor DOWN reason.
    pub(crate) fn down(
        ref_id: Ref,
        object: MonitorObject,
        roots: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact(
            Some(roots),
            1,
            ResidentSignalRecipeKind::Down { ref_id, object },
        )
    }

    /// Prepare one system-task request identifier.
    #[doc(hidden)]
    pub fn system_task(
        roots: OwnedTermCohort,
        requester: dreamvm_term::Pid,
        kind: SystemTaskKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let kind = match kind {
            SystemTaskKind::GarbageCollect { mode } => {
                StagedSystemTaskKind::GarbageCollect { mode }
            }
            SystemTaskKind::CheckProcessCode { module } => {
                StagedSystemTaskKind::CheckProcessCode { module }
            }
        };
        Self::exact(
            Some(roots),
            1,
            ResidentSignalRecipeKind::SystemTask { requester, kind },
        )
    }

    /// Prepare an alias-message payload. Roots are ordered as message, then
    /// optional live sequential-trace label.
    pub(crate) fn alias_message(
        alias: Ref,
        roots: OwnedTermCohort,
        token: ResidentStagedSeqTrace,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = 1 + usize::from(matches!(token, ResidentStagedSeqTrace::Live(_)));
        Self::exact(
            Some(roots),
            expected,
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                token,
                priority,
            },
        )
    }

    fn root_count(&self) -> usize {
        self.roots.as_ref().map_or(0, |roots| match roots {
            ResidentSignalOwnedRoots::Cohort(cohort) => cohort.len(),
            ResidentSignalOwnedRoots::ExitReasonAndTrace { .. } => 2,
        })
    }

    /// Validate that this recipe owns one destination reason selected by the
    /// enclosing owner-exit transaction.
    #[doc(hidden)]
    pub(crate) fn owns_selected_owner_exit_reason(&self) -> bool {
        matches!(
            self.kind,
            ResidentSignalRecipeKind::Exit {
                link_exit: true,
                ..
            } | ResidentSignalRecipeKind::Down { .. }
        )
    }

    /// Replace the owner-exit reason while retaining exact trace metadata.
    ///
    /// The replacement arrives as one preallocated one-role cohort. An
    /// untraced signal keeps that cohort intact. A traced link retires its old
    /// reason, preserves its already-clocked label, and stores the two opaque
    /// owners separately for the guarded multi-backing destination import.
    #[doc(hidden)]
    pub(crate) fn replace_selected_owner_exit_reason(&mut self, replacement: OwnedTermCohort) {
        assert_eq!(
            replacement.len(),
            1,
            "one owner-exit replacement destination retains one new reason"
        );
        assert!(
            self.owns_selected_owner_exit_reason(),
            "only established owner-exit recipes replace their reason"
        );
        match &mut self.kind {
            ResidentSignalRecipeKind::Exit { reason, trace, .. } => {
                if trace.is_none() {
                    drop(
                        self.roots
                            .replace(ResidentSignalOwnedRoots::Cohort(replacement)),
                    );
                    *reason = ResidentSignalExitKind::Abnormal;
                    return;
                }

                let mut replacement_terms = replacement.into_terms();
                let replacement = replacement_terms
                    .next()
                    .expect("one replacement cohort retains one reason");
                debug_assert!(replacement_terms.next().is_none());
                let old = self
                    .roots
                    .take()
                    .expect("a traced owner-exit recipe retains its label");
                let label = match old {
                    ResidentSignalOwnedRoots::Cohort(cohort) => {
                        let mut terms = cohort.into_terms();
                        if matches!(reason, ResidentSignalExitKind::Abnormal) {
                            drop(
                                terms
                                    .next()
                                    .expect("an abnormal traced exit retains its old reason"),
                            );
                        }
                        let label = terms.next().expect("a traced owner exit retains its label");
                        debug_assert!(terms.next().is_none());
                        label
                    }
                    ResidentSignalOwnedRoots::ExitReasonAndTrace {
                        reason: old_reason,
                        label,
                    } => {
                        drop(old_reason);
                        label
                    }
                };
                self.roots = Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                    reason: replacement,
                    label,
                });
                *reason = ResidentSignalExitKind::Abnormal;
            }
            ResidentSignalRecipeKind::Down { .. } => {
                drop(
                    self.roots
                        .replace(ResidentSignalOwnedRoots::Cohort(replacement)),
                );
            }
            ResidentSignalRecipeKind::PortExit { .. }
            | ResidentSignalRecipeKind::SystemTask { .. }
            | ResidentSignalRecipeKind::AliasMessage { .. } => {
                unreachable!("the owner-exit replacement census excludes this recipe")
            }
        }
    }

    fn is_high_priority(&self) -> bool {
        matches!(
            &self.kind,
            ResidentSignalRecipeKind::Exit {
                reason: ResidentSignalExitKind::Kill,
                link_exit: false,
                ..
            }
        )
    }

    fn into_prepared_signal(self) -> (Option<ResidentSignalOwnedRoots>, PreparedSignalTarget) {
        let Self { roots, kind } = self;
        let storage = PreparedSignalTarget::storage();
        let target = match kind {
            ResidentSignalRecipeKind::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            } => match (reason, trace) {
                (ResidentSignalExitKind::Normal, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        reason: ExitReason::Normal,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::SystemLimit, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        reason: ExitReason::SystemLimit,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Kill, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        reason: ExitReason::Kill,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Abnormal, None) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitReason {
                        from,
                        link_exit,
                        normal_kills,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Normal, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        reason: PreparedScalarExitReason::Normal,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
                (ResidentSignalExitKind::SystemLimit, Some(metadata)) => {
                    PreparedSignalTarget::One {
                        storage,
                        purpose: PreparedOneRootSignal::ExitTrace {
                            from,
                            reason: PreparedScalarExitReason::SystemLimit,
                            link_exit,
                            normal_kills,
                            metadata,
                            priority,
                        },
                    }
                }
                (ResidentSignalExitKind::Kill, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        reason: PreparedScalarExitReason::Kill,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Abnormal, Some(metadata)) => PreparedSignalTarget::Two {
                    storage,
                    purpose: PreparedTwoRootSignal::ExitReasonAndTrace {
                        from,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
            },
            ResidentSignalRecipeKind::PortExit { from, reason } => match reason {
                ResidentSignalExitKind::Normal => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::Normal,
                    },
                },
                ResidentSignalExitKind::SystemLimit => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::SystemLimit,
                    },
                },
                ResidentSignalExitKind::Kill => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::Kill,
                    },
                },
                ResidentSignalExitKind::Abnormal => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::PortExitReason { from },
                },
            },
            ResidentSignalRecipeKind::Down { ref_id, object } => PreparedSignalTarget::One {
                storage,
                purpose: PreparedOneRootSignal::Down { ref_id, object },
            },
            ResidentSignalRecipeKind::SystemTask { requester, kind } => PreparedSignalTarget::One {
                storage,
                purpose: PreparedOneRootSignal::SystemTask { requester, kind },
            },
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                token,
                priority,
            } => match token {
                ResidentStagedSeqTrace::Preserve => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::AliasMessage {
                        alias,
                        token: PreparedScalarMessageToken::Preserve,
                        priority,
                    },
                },
                ResidentStagedSeqTrace::Reset => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::AliasMessage {
                        alias,
                        token: PreparedScalarMessageToken::Reset,
                        priority,
                    },
                },
                ResidentStagedSeqTrace::Live(metadata) => PreparedSignalTarget::Two {
                    storage,
                    purpose: PreparedTwoRootSignal::AliasMessageAndTrace {
                        alias,
                        metadata,
                        priority,
                    },
                },
            },
        };
        (roots, target)
    }

    fn retain_scalar_contract(&self) {
        match &self.kind {
            ResidentSignalRecipeKind::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            } => {
                let _: &dreamvm_term::Pid = from;
                let _: &ResidentSignalExitKind = reason;
                let _: &bool = link_exit;
                let _: &bool = normal_kills;
                let _: &Option<ResidentSeqTraceMetadata> = trace;
                let _: &bool = priority;
            }
            ResidentSignalRecipeKind::PortExit { from, reason } => {
                let _: &dreamvm_term::Port = from;
                let _: &ResidentSignalExitKind = reason;
            }
            ResidentSignalRecipeKind::Down { ref_id, object } => {
                let _: &Ref = ref_id;
                let _: &MonitorObject = object;
            }
            ResidentSignalRecipeKind::SystemTask { requester, kind } => {
                let _: &dreamvm_term::Pid = requester;
                let _: &StagedSystemTaskKind = kind;
            }
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                token,
                priority,
            } => {
                let _: &Ref = alias;
                let _: &ResidentStagedSeqTrace = token;
                let _: &bool = priority;
            }
        }
    }
}

/// Complete unvalidated signal purpose retained across typed arity rejection.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSignalPublicationDraft {
    roots: Option<ResidentSignalOwnedRoots>,
    kind: ResidentSignalRecipeKind,
}

/// Typed mismatch between one purpose recipe and its detached root cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentSignalRecipeRejection {
    /// The cohort does not contain the exact semantic role arity.
    RootArity {
        /// Required role count for the purpose recipe.
        expected: usize,
        /// Supplied cohort length.
        observed: usize,
        /// Complete unconsumed purpose draft, including scalar metadata.
        draft: ResidentSignalPublicationDraft,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSignalRecipeRejection {
    /// Recover the exact unconsumed purpose draft.
    #[must_use]
    pub fn into_draft(self) -> ResidentSignalPublicationDraft {
        match self {
            Self::RootArity { draft, .. } => draft,
        }
    }
}

/// Failure to reserve one exclusive resident inbox publication epoch.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentInboxPublicationReservationRejection {
    /// Another prepared or committed publication still owns the inbox.
    Busy,
    /// This inbox exhausted its checked, never-reused epoch space.
    EpochExhausted,
}

/// Why a scheduler-built message could not reserve its exact mailbox shape.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageInsertionReservationRejection {
    RootArity,
    CounterOverflow,
    Reservation(ResidentInboxPublicationReservationRejection),
    Allocation(std::collections::TryReserveError),
}

/// Precommit rejection of an exact resident inbox publication credit.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentInboxPublicationCreditRejection {
    /// The candidate was prepared by a different inbox.
    ForeignInbox,
    /// The candidate no longer owns the inbox's active reservation epoch.
    StaleEpoch,
    /// Queue structure changed after the candidate reserved its exact shape.
    StructureChanged,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct InboxPublicationBrand {
    issued_epoch: AtomicU64,
    active_epoch: AtomicU64,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct InboxPublicationIdentity {
    brand: Arc<InboxPublicationBrand>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl InboxPublicationIdentity {
    fn new() -> Self {
        Self {
            brand: Arc::new(InboxPublicationBrand {
                issued_epoch: AtomicU64::new(0),
                active_epoch: AtomicU64::new(0),
            }),
        }
    }

    fn reserve(
        &self,
    ) -> Result<InboxPublicationReservation, ResidentInboxPublicationReservationRejection> {
        if self.brand.active_epoch.load(Ordering::Acquire) != 0 {
            return Err(ResidentInboxPublicationReservationRejection::Busy);
        }
        let prior = self
            .brand
            .issued_epoch
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                epoch.checked_add(1)
            })
            .map_err(|_| ResidentInboxPublicationReservationRejection::EpochExhausted)?;
        let epoch =
            NonZeroU64::new(prior + 1).expect("the checked inbox publication epoch is never zero");
        if self
            .brand
            .active_epoch
            .compare_exchange(0, epoch.get(), Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ResidentInboxPublicationReservationRejection::Busy);
        }
        Ok(InboxPublicationReservation {
            brand: Arc::clone(&self.brand),
            epoch,
            rollback: None,
            cancel_on_drop: true,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InboxPublicationSnapshot {
    entries_len: usize,
    entries_capacity: usize,
    priority_messages_len: usize,
    priority_messages_capacity: usize,
    high_prio_len: usize,
    high_prio_capacity: usize,
    save_ptr: usize,
    priority_save_ptr: usize,
    message_counts: u64,
    signal_count: usize,
    signal_floor: usize,
    removals: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InboxPublicationFinalState {
    entries_len: usize,
    entries_capacity: usize,
    priority_messages_len: usize,
    priority_messages_capacity: usize,
    high_prio_len: usize,
    high_prio_capacity: usize,
    save_ptr: usize,
    priority_save_ptr: usize,
    message_counts: u64,
    signal_count: usize,
    signal_floor: usize,
    removals: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl InboxPublicationSnapshot {
    fn after_message(
        self,
        priority: bool,
        message_counts: u64,
    ) -> Option<InboxPublicationFinalState> {
        Some(InboxPublicationFinalState {
            entries_len: if priority {
                self.entries_len
            } else {
                self.entries_len.checked_add(1)?
            },
            entries_capacity: self.entries_capacity,
            priority_messages_len: if priority {
                self.priority_messages_len.checked_add(1)?
            } else {
                self.priority_messages_len
            },
            priority_messages_capacity: self.priority_messages_capacity,
            high_prio_len: self.high_prio_len,
            high_prio_capacity: self.high_prio_capacity,
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            message_counts,
            signal_count: self.signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        })
    }

    fn after_signal(
        self,
        lane: ResidentSignalPublicationLane,
        signal_count: usize,
    ) -> Option<InboxPublicationFinalState> {
        Some(InboxPublicationFinalState {
            entries_len: match lane {
                ResidentSignalPublicationLane::Normal => self.entries_len.checked_add(1)?,
                ResidentSignalPublicationLane::HighPriority => self.entries_len,
            },
            entries_capacity: self.entries_capacity,
            priority_messages_len: self.priority_messages_len,
            priority_messages_capacity: self.priority_messages_capacity,
            high_prio_len: match lane {
                ResidentSignalPublicationLane::Normal => self.high_prio_len,
                ResidentSignalPublicationLane::HighPriority => self.high_prio_len.checked_add(1)?,
            },
            high_prio_capacity: self.high_prio_capacity,
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            message_counts: self.message_counts,
            signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
struct InboxPublicationRollback {
    snapshot: InboxPublicationSnapshot,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct InboxPublicationReservation {
    brand: Arc<InboxPublicationBrand>,
    epoch: NonZeroU64,
    rollback: Option<InboxPublicationRollback>,
    cancel_on_drop: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl InboxPublicationReservation {
    fn seal(mut self, snapshot: InboxPublicationSnapshot) -> Self {
        self.rollback = Some(InboxPublicationRollback { snapshot });
        self
    }

    fn validate(
        &self,
        inbox: &Inbox,
        final_state: InboxPublicationFinalState,
        expected_final_state: Option<InboxPublicationFinalState>,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        if !Arc::ptr_eq(&self.brand, &inbox.publication_identity.brand) {
            return Err(ResidentInboxPublicationCreditRejection::ForeignInbox);
        }
        if self.brand.active_epoch.load(Ordering::Acquire) != self.epoch.get() {
            return Err(ResidentInboxPublicationCreditRejection::StaleEpoch);
        }
        let Some(rollback) = self.rollback else {
            return Err(ResidentInboxPublicationCreditRejection::StructureChanged);
        };
        if rollback.snapshot != inbox.publication_snapshot()
            || expected_final_state != Some(final_state)
        {
            return Err(ResidentInboxPublicationCreditRejection::StructureChanged);
        }
        Ok(())
    }

    fn arm_postcommit(&mut self) {
        self.cancel_on_drop = false;
    }

    fn finish(self) {
        self.brand.active_epoch.store(0, Ordering::Release);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for InboxPublicationReservation {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            let _ = self.brand.active_epoch.compare_exchange(
                self.epoch.get(),
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

/// Allocation-complete resident signal awaiting the scheduler-owned heap
/// install transaction.
///
/// Its inert slots and recipe remain private. The future upper terminal must
/// prepare the existing owned-term cohort installer under the complete
/// RootInventory, fill every slot, convert the typed recipe, and only then
/// return a publishable signal. This process-only cut intentionally exposes no
/// raw slot or panic fallback.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared resident signal must install or retire"]
pub struct PreparedResidentSignalPublication {
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prevalidated resident signal must install in its exact scheduler terminal"]
pub struct PrevalidatedResidentSignalPublication {
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one system-task reply message.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a prevalidated system-task reply must install or retire"]
pub struct PrevalidatedResidentSystemTaskReplyPublication {
    reservation: InboxMessageInsertionReservation,
    request_id: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tag: erly_symbols::Atom,
    result: bool,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected process-exit trace.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a prevalidated exit trace must install or retire"]
pub struct PrevalidatedResidentExitTracePublication {
    reservation: InboxMessageInsertionReservation,
    reason: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tracee: dreamvm_term::Pid,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Debug for PrevalidatedResidentExitTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentExitTracePublication")
            .field("tracee", &self.tracee)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Debug for PrevalidatedResidentSystemTaskReplyPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSystemTaskReplyPublication")
            .field("tag", &self.tag)
            .field("result", &self.result)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct ResidentSignalPublicationCredit {
    reservation: InboxPublicationReservation,
    lane: ResidentSignalPublicationLane,
    after_signal_count: usize,
    final_state: InboxPublicationFinalState,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
enum ResidentSignalPublicationLane {
    Normal,
    HighPriority,
}

/// Failure before one signal owns destination capacity or resident slots.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentSignalPublicationPreparationError {
    /// Another candidate owns the inbox or its epoch space is exhausted.
    Reservation {
        /// Exact reservation rejection.
        rejection: ResidentInboxPublicationReservationRejection,
        /// Unconsumed purpose recipe.
        recipe: ResidentSignalPublicationRecipe,
    },
    /// The selected signal deque rejected capacity.
    Allocation {
        /// Exact allocator rejection.
        error: std::collections::TryReserveError,
        /// Unconsumed purpose recipe.
        recipe: ResidentSignalPublicationRecipe,
    },
    /// The process signal counter cannot represent another accepted signal.
    CounterOverflow {
        /// Unconsumed purpose recipe.
        recipe: ResidentSignalPublicationRecipe,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSignalPublicationPreparationError {
    /// Recover the exact unconsumed recipe.
    #[must_use]
    pub fn into_recipe(self) -> ResidentSignalPublicationRecipe {
        match self {
            Self::Reservation { recipe, .. }
            | Self::Allocation { recipe, .. }
            | Self::CounterOverflow { recipe } => recipe,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum ResidentIdentitySignalPublicationPreparationError {
    Reservation {
        rejection: ResidentInboxPublicationReservationRejection,
        signal: Signal,
    },
    Allocation {
        signal: Signal,
    },
    CounterOverflow {
        signal: Signal,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentIdentitySignalPublicationPreparationError {
    fn into_parts(self) -> (Option<ResidentInboxPublicationReservationRejection>, Signal) {
        match self {
            Self::Reservation { rejection, signal } => (Some(rejection), signal),
            Self::Allocation { signal } | Self::CounterOverflow { signal } => (None, signal),
        }
    }
}

/// Allocation-complete, unpublished resident mailbox transaction.
///
/// The destination owner mints both inert slots through [`crate::ResidentOps`].
/// The only operation that can fill them consumes a prepared GC installer and
/// the coupled detached source. No raw word or mutable slot is exposed.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared resident mailbox publication must install or retire"]
pub struct PreparedResidentInboxPublication {
    credit: ResidentInboxPublicationCredit,
    cohort: dreamvm_term::RegionSetDetachedMailboxCohort,
    payload: ExecutionWord,
    token: ResidentInboxMsgToken,
    priority: bool,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct ResidentInboxPublicationCredit {
    reservation: InboxPublicationReservation,
    after_counts: u64,
    final_state: InboxPublicationFinalState,
}

/// Allocation-complete slot for one scheduler-built mailbox message.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a reserved mailbox insertion must publish or cancel"]
pub struct InboxMessageInsertionReservation {
    credit: ResidentInboxPublicationCredit,
    token: InboxMessageTokenPurpose,
    priority: bool,
    root_count: usize,
}

/// Credit-validated resident message awaiting its exact scheduler heap install.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prevalidated resident message must install in its exact scheduler terminal"]
pub struct PrevalidatedResidentInboxPublication {
    credit: ResidentInboxPublicationCredit,
    cohort: dreamvm_term::RegionSetDetachedMailboxCohort,
    payload: ExecutionWord,
    token: ResidentInboxMsgToken,
    priority: bool,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Installed inbox payload owned only by the scheduler's mandatory terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum SchedulerResidentInboxPostcommitKind {
    Message {
        credit: ResidentInboxPublicationCredit,
        entry: InboxEntry,
        priority: bool,
    },
    Signal {
        credit: ResidentSignalPublicationCredit,
        signal: Box<Signal>,
    },
}

/// Owner-qualified postcommit carrier for one mandatory inbox publication.
///
/// Rust visibility requires this token to cross from `dreamvm-process` into
/// the scheduler crate. Its sole caller is source-guarded to the private
/// active-resident terminal. It is not cloneable and exposes no payload. Drop
/// before publication fails closed while retaining the active inbox epoch, so
/// no later reservation can overtake an irreversible heap commit.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a committed resident inbox publication must publish before the scheduler terminal returns"]
pub struct SchedulerResidentInboxPostcommitPublication {
    kind: SchedulerResidentInboxPostcommitKind,
    retirement_incident: bool,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Exact inbox authority for one allocation-complete postcommit publication.
///
/// The reservation and prevalidation phases retain no inbox borrow, so the
/// scheduler may construct its complete root inventory and commit the heap
/// install. Only then does it bind the opaque postcommit carrier back to the
/// exact process inbox. Consuming this session performs the no-error queue
/// publication while the mutable inbox authority remains unforgeable.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a prepared postcommit inbox publication must publish before the scheduler terminal returns"]
pub struct PreparedSchedulerResidentInboxPostcommitPublication<'inbox> {
    inbox: &'inbox mut Inbox,
    publication: SchedulerResidentInboxPostcommitPublication,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSchedulerResidentInboxPostcommitPublication<'_> {
    /// Publish the installed message or signal without allocation or failure.
    #[doc(hidden)]
    pub fn publish(self) -> bool {
        let Self { inbox, publication } = self;
        inbox.publish_scheduler_resident_inbox_postcommit(publication)
    }
}

/// Temporary reason a guarded staged front could not enter its destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxPublicationRetry<InventoryError> {
    /// The complete holder inventory was temporarily unavailable.
    Inventory(InventoryError),
    /// Exact root scratch could not be reserved before source transit.
    RootScratchAllocation,
}

/// One brand-validated selected staged entry awaiting its holder inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum PrevalidatedResidentStagedPublication {
    /// Detached mailbox payload and token cohort.
    Message(PrevalidatedResidentInboxPublication),
    /// Destination-built resident signal recipe.
    Signal(PrevalidatedResidentSignalPublication),
    /// Rootless identity-only signal.
    Identity(PrevalidatedResidentSignalPublication),
    /// Destination-built system-task reply message.
    SystemTaskReply(PrevalidatedResidentSystemTaskReplyPublication),
    /// Destination-built selected process-exit trace message.
    ExitTrace(PrevalidatedResidentExitTracePublication),
    /// Destination-prevalidated request retaining its exact false reply.
    SystemTaskRequest {
        publication: PrevalidatedResidentSignalPublication,
        failure: Option<Box<crate::PreparedResidentSignalDelivery>>,
    },
}

/// Failure before one selected staged front enters source transit.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentStagedPublicationPreparationFailure {
    /// Temporary recipe storage rejection retained the exact entry.
    Retry(StagedEntry),
    /// A permanent brand, counter, or source invariant rejected the entry.
    Fatal(StagedEntry),
}

/// Why a native holder could not consume one selected staged front.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentRootlessStagedPublicationPreparationFailure {
    /// A rooted message or recipe remains ordered until a rooted holder runs.
    Rooted,
    /// A permanent brand, counter, or source invariant rejected the entry.
    Fatal,
}

/// Precommit failure from the sole scheduler-owned resident inbox installer.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxPublicationInstallFailure<InventoryError> {
    /// No source entered transit; restore this exact message at producer front.
    RetryMessage {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original staged owner with its reservation cancelled.
        message: ResidentStagedMessage,
    },
    /// No source entered transit; restore this exact signal at producer front.
    RetrySignal {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original staged recipe with its reservation cancelled.
        recipe: ResidentSignalPublicationRecipe,
    },
    /// No source entered transit; restore this exact reply at producer front.
    RetrySystemTaskReply {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSystemTaskReplyRecipe,
    },
    /// No source entered transit; restore this exact exit trace at front.
    RetryExitTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentExitTraceRecipe,
    },
    /// The message source or term domain was permanently invalid.
    MessagePreparation,
    /// The signal source, arity, atom, or term domain was permanently invalid.
    SignalPreparation,
    /// The system-task reply source or term build was permanently invalid.
    SystemTaskReplyPreparation,
    /// The exit-trace source or term build was permanently invalid.
    ExitTracePreparation,
    /// The prepared source rejected after entering its one-way transit.
    Install(RegionSetFragmentInstallFailure),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_prevalidated_message(
    credit: ResidentInboxPublicationCredit,
    cohort: dreamvm_term::RegionSetDetachedMailboxCohort,
    token: ResidentInboxMsgToken,
    priority: bool,
) -> ResidentStagedMessage {
    drop(credit);
    let token = match token {
        ResidentInboxMsgToken::Undefined => ResidentStagedSeqTrace::Preserve,
        ResidentInboxMsgToken::Nil => ResidentStagedSeqTrace::Reset,
        ResidentInboxMsgToken::Token(token) => ResidentStagedSeqTrace::Live(token.metadata),
    };
    ResidentStagedMessage {
        cohort,
        token,
        priority,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_prevalidated_signal(
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
) -> ResidentSignalPublicationRecipe {
    drop(credit);
    ResidentSignalPublicationRecipe {
        roots,
        kind: target.into_recipe_kind(),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_prepared_message(
    publication: PreparedResidentInboxPublication,
) -> ResidentStagedMessage {
    let PreparedResidentInboxPublication {
        credit,
        cohort,
        payload: _,
        token,
        priority,
        _thread_bound: _,
    } = publication;
    restore_prevalidated_message(credit, cohort, token, priority)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_prepared_signal(
    publication: PreparedResidentSignalPublication,
) -> ResidentSignalPublicationRecipe {
    let PreparedResidentSignalPublication {
        credit,
        roots,
        target,
        _thread_bound: _,
    } = publication;
    restore_prevalidated_signal(credit, roots, target)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_identity_signal(
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
) -> Signal {
    drop(credit);
    assert!(
        roots.is_none(),
        "an identity publication retains no term roots"
    );
    let PreparedSignalTarget::Zero { storage: _, signal } = target else {
        unreachable!("an identity publication retains one scalar target")
    };
    signal
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_prevalidated_system_task_reply(
    publication: PrevalidatedResidentSystemTaskReplyPublication,
) -> ResidentSystemTaskReplyRecipe {
    let PrevalidatedResidentSystemTaskReplyPublication {
        reservation,
        request_id,
        plan,
        tag,
        result,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled reply retains its semantic plan"));
    ResidentSystemTaskReplyRecipe::from_prepared_parts(
        request_id.expect("an uninstalled reply retains its request identifier"),
        tag,
        result,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_prevalidated_exit_trace(
    publication: PrevalidatedResidentExitTracePublication,
) -> ResidentExitTraceRecipe {
    let PrevalidatedResidentExitTracePublication {
        reservation,
        reason,
        plan,
        tracee,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled exit trace retains its semantic plan"));
    ResidentExitTraceRecipe::from_prepared_parts(
        reason.expect("an uninstalled exit trace retains its selected reason"),
        tracee,
        timestamp,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentStagedPublication {
    /// Recover the exact uninstalled producer entry.
    #[doc(hidden)]
    pub fn into_staged_entry(self) -> StagedEntry {
        match self {
            Self::Message(publication) => {
                let PrevalidatedResidentInboxPublication {
                    credit,
                    cohort,
                    payload: _,
                    token,
                    priority,
                    _thread_bound: _,
                } = publication;
                StagedEntry::ResidentMessage(restore_prevalidated_message(
                    credit, cohort, token, priority,
                ))
            }
            Self::Signal(publication) => {
                let PrevalidatedResidentSignalPublication {
                    credit,
                    roots,
                    target,
                    _thread_bound: _,
                } = publication;
                StagedEntry::Signal(Box::new(StagedSignal::from_resident_recipe(
                    restore_prevalidated_signal(credit, roots, target),
                )))
            }
            Self::Identity(publication) => {
                let PrevalidatedResidentSignalPublication {
                    credit,
                    roots,
                    target,
                    _thread_bound: _,
                } = publication;
                StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(
                    restore_identity_signal(credit, roots, target),
                )))
            }
            Self::SystemTaskReply(publication) => StagedEntry::ResidentSystemTaskReply(
                restore_prevalidated_system_task_reply(publication),
            ),
            Self::ExitTrace(publication) => {
                StagedEntry::ResidentExitTrace(restore_prevalidated_exit_trace(publication))
            }
            Self::SystemTaskRequest {
                publication,
                failure,
            } => {
                let PrevalidatedResidentSignalPublication {
                    credit,
                    roots,
                    target,
                    _thread_bound: _,
                } = publication;
                StagedEntry::ResidentSystemTaskRequest {
                    signal: Box::new(StagedSignal::from_resident_recipe(
                        restore_prevalidated_signal(credit, roots, target),
                    )),
                    failure,
                }
            }
        }
    }

    /// Separate a system-task fallback from the destination installer.
    #[doc(hidden)]
    pub fn into_selected_system_task_install_parts(
        self,
    ) -> (Self, Option<crate::PreparedResidentSignalDelivery>) {
        match self {
            Self::SystemTaskRequest {
                publication,
                failure,
            } => (Self::Signal(publication), failure.map(|failure| *failure)),
            publication => (publication, None),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentInboxPublication {
    /// Install the coupled payload and label under one complete root inventory.
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            mut credit,
            cohort,
            mut payload,
            mut token,
            priority,
            _thread_bound: _,
        } = self;
        let live_label = match &mut token {
            ResidentInboxMsgToken::Token(token) => Some(&mut token.label),
            ResidentInboxMsgToken::Undefined | ResidentInboxMsgToken::Nil => None,
        };
        let installer = match heap.prepare_fragment_root_install(lease, admit) {
            Ok(installer) => installer,
            Err(ProcessRegionFragmentInstallPreparationFailure::Inventory(failure)) => {
                return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    message: restore_prevalidated_message(credit, cohort, token, priority),
                });
            }
            Err(ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure) => {
                return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                    failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                    message: restore_prevalidated_message(credit, cohort, token, priority),
                });
            }
            Err(ProcessRegionFragmentInstallPreparationFailure::TermDomain(_)) => {
                return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
            }
        };
        let commit = installer
            .install_prepared_mailbox_cohort(cohort, &mut payload, live_label)
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: payload,
                    token,
                },
                priority,
            },
            retirement_incident: commit.retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentSystemTaskReplyPublication {
    /// Build and install one reply under the requester's complete inventory.
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            reservation,
            mut request_id,
            mut plan,
            tag,
            result,
            mut output,
            _thread_bound: _,
        } = self;
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut request_id,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySystemTaskReply {
                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                        recipe: ResidentSystemTaskReplyRecipe::from_prepared_parts(
                            request_id.expect("inventory rejection retains the request identifier"),
                            tag,
                            result,
                        ),
                    },
                );
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            ) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySystemTaskReply {
                        failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                        recipe: ResidentSystemTaskReplyRecipe::from_prepared_parts(
                            request_id.expect("scratch rejection retains the request identifier"),
                            tag,
                            result,
                        ),
                    },
                );
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::SystemTaskReplyPreparation);
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
        built.publish_into(&mut output);
        let InboxMessageInsertionReservation {
            mut credit,
            token,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                },
                priority,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentExitTracePublication {
    /// Build and install one exit event under the tracer's complete inventory.
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            reservation,
            mut reason,
            mut plan,
            tracee,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut reason,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryExitTrace {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: ResidentExitTraceRecipe::from_prepared_parts(
                        reason.expect("inventory rejection retains the trace reason"),
                        tracee,
                        timestamp,
                    ),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            ) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryExitTrace {
                    failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                    recipe: ResidentExitTraceRecipe::from_prepared_parts(
                        reason.expect("scratch rejection retains the trace reason"),
                        tracee,
                        timestamp,
                    ),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::ExitTracePreparation);
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
        built.publish_into(&mut output);
        let InboxMessageInsertionReservation {
            mut credit,
            token,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                },
                priority,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentSignalPublication {
    /// Recover one rootless identity signal which never entered publication.
    #[doc(hidden)]
    pub fn into_identity_staged_entry(self) -> StagedEntry {
        let Self {
            credit,
            roots,
            target,
            _thread_bound: _,
        } = self;
        drop(credit);
        assert!(
            roots.is_none(),
            "an identity publication retains no term roots"
        );
        let PreparedSignalTarget::Zero { storage: _, signal } = target else {
            unreachable!("an identity publication retains one scalar target")
        };
        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal)))
    }

    pub(crate) fn into_rootless_scheduler_postcommit(
        self,
    ) -> Result<SchedulerResidentInboxPostcommitPublication, Self> {
        let Self {
            mut credit,
            roots,
            target,
            _thread_bound: _,
        } = self;
        match (roots, target) {
            (
                None,
                PreparedSignalTarget::Zero {
                    mut storage,
                    signal,
                },
            ) => {
                *storage = signal;
                credit.reservation.arm_postcommit();
                Ok(SchedulerResidentInboxPostcommitPublication {
                    kind: SchedulerResidentInboxPostcommitKind::Signal {
                        credit,
                        signal: storage,
                    },
                    retirement_incident: false,
                    _thread_bound: std::marker::PhantomData,
                })
            }
            (roots, target) => Err(Self {
                credit,
                roots,
                target,
                _thread_bound: std::marker::PhantomData,
            }),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentSignalPublication {
    /// Install zero, one, or two signal roles under one complete inventory.
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            mut credit,
            roots: owned,
            target,
            _thread_bound: _,
        } = self;
        let root_count = target.root_count();
        let mut retirement_incident = false;
        let owner_nil = heap.nil();
        let mut outputs = [owner_nil; 2];
        if let Some(owned) = owned {
            match owned {
                ResidentSignalOwnedRoots::Cohort(owned) => {
                    let mut owned = Some(owned);
                    let installer = match heap.prepare_guarded_owned_term_cohort_install(
                        lease,
                        &mut owned,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                        admit,
                    ) {
                        Ok(installer) => installer,
                        Err(
                            ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory(
                                failure,
                            ),
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::Inventory(failure),
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    owned.take().map(ResidentSignalOwnedRoots::Cohort),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    owned.take().map(ResidentSignalOwnedRoots::Cohort),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermCohortInstallPreparationFailure::TermDomain(_)
                            | ProcessRegionOwnedTermCohortInstallPreparationFailure::OwnedTerm(_)
                            | ProcessRegionOwnedTermCohortInstallPreparationFailure::OutputArity {
                                ..
                            },
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                    };
                    let commit = installer
                        .install()
                        .map_err(ResidentInboxPublicationInstallFailure::Install)?;
                    retirement_incident = commit.retirement_incident;
                }
                ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label } => {
                    let mut roles = Vec::new();
                    if roles.try_reserve_exact(2).is_err() || roles.capacity() != 2 {
                        return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                            failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                            recipe: restore_prevalidated_signal(
                                credit,
                                Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                                    reason,
                                    label,
                                }),
                                target,
                            ),
                        });
                    }
                    roles.push(reason);
                    roles.push(label);
                    let mut roles = Some(roles);
                    let installer = match heap.prepare_guarded_owned_term_import_batch_install(
                        lease,
                        &mut roles,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                        admit,
                    ) {
                        Ok(installer) => installer,
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory(
                                failure,
                            ),
                        ) => {
                            let mut roles = roles
                                .take()
                                .expect("inventory rejection preserves replacement roles")
                                .into_iter();
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::Inventory(failure),
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                                        reason: roles.next().expect("reason role is retained"),
                                        label: roles.next().expect("label role is retained"),
                                    }),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
                        ) => {
                            let mut roles = roles
                                .take()
                                .expect("scratch rejection preserves replacement roles")
                                .into_iter();
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                                        reason: roles.next().expect("reason role is retained"),
                                        label: roles.next().expect("label role is retained"),
                                    }),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain(_)
                            | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm(_)
                            | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                                ..
                            },
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                    };
                    let commit = installer
                        .install_import_batch()
                        .map_err(ResidentInboxPublicationInstallFailure::Install)?;
                    retirement_incident = commit.retirement_incident;
                }
            }
        } else {
            match heap.admit_guarded_resident_inbox_roots(lease, admit) {
                Ok(roots) => drop(roots),
                Err(ProcessRegionFragmentInstallPreparationFailure::Inventory(failure)) => {
                    return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                        recipe: restore_prevalidated_signal(credit, None, target),
                    });
                }
                Err(
                    ProcessRegionFragmentInstallPreparationFailure::TermDomain(_)
                    | ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure,
                ) => return Err(ResidentInboxPublicationInstallFailure::SignalPreparation),
            }
        }
        let signal = target.install(outputs);
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrevalidatedResidentStagedPublication {
    pub(crate) fn into_rootless_scheduler_postcommit(
        self,
    ) -> Result<SchedulerResidentInboxPostcommitPublication, Self> {
        let Self::Identity(publication) = self else {
            return Err(self);
        };
        publication
            .into_rootless_scheduler_postcommit()
            .map_err(Self::Identity)
    }
}

/// Failure to make one resident mailbox publication allocation-complete.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxPublicationPreparationError {
    /// Another candidate owns the inbox or its epoch space is exhausted.
    Reservation {
        /// Exact reservation rejection.
        rejection: ResidentInboxPublicationReservationRejection,
        /// Unconsumed staged owner, available for retry or retirement.
        message: ResidentStagedMessage,
    },
    /// The deque rejected capacity for the exact one-entry insertion.
    Allocation {
        /// Exact allocator rejection.
        error: std::collections::TryReserveError,
        /// Unconsumed staged owner, available for retry or retirement.
        message: ResidentStagedMessage,
    },
    /// The packed message or root counter would exceed its supported bound.
    CounterOverflow {
        /// Unconsumed staged owner, available for retry or retirement.
        message: ResidentStagedMessage,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentInboxPublicationPreparationError {
    /// Recover the exact unconsumed staged owner.
    #[must_use]
    #[doc(hidden)]
    pub fn into_message(self) -> ResidentStagedMessage {
        match self {
            Self::Reservation { message, .. }
            | Self::Allocation { message, .. }
            | Self::CounterOverflow { message } => message,
        }
    }
}

/// Layout-neutral message and GC-root accounting for one inbox.
///
/// The supported runtime uses 64-bit words. The low field retains the former
/// hot message counter, while the high field adds the exact mutable-root count
/// without adding another word to every process. A mailbox cannot approach the
/// message bound before its entries exhaust the supported process heap.
#[derive(Default)]
struct InboxMessageCounts(u64);

impl InboxMessageCounts {
    const MESSAGE_BITS: u32 = 31;
    const MESSAGE_MASK: u64 = (1_u64 << Self::MESSAGE_BITS) - 1;
    const ROOT_SHIFT: u32 = Self::MESSAGE_BITS;
    const ROOT_MAX: u64 = (1_u64 << (u64::BITS - Self::ROOT_SHIFT)) - 1;

    #[inline]
    fn message_len(&self) -> usize {
        usize::try_from(self.0 & Self::MESSAGE_MASK)
            .expect("the packed inbox message count fits usize")
    }

    #[inline]
    fn gc_root_count(&self) -> usize {
        usize::try_from(self.0 >> Self::ROOT_SHIFT).expect("the packed inbox root count fits usize")
    }

    fn add(&mut self, messages: usize, gc_roots: usize) {
        *self = self
            .checked_add(messages, gc_roots)
            .expect("inbox message or GC root count overflowed");
    }

    fn checked_add(&self, messages: usize, gc_roots: usize) -> Option<Self> {
        let messages = self.message_len().checked_add(messages)?;
        let gc_roots = self.gc_root_count().checked_add(gc_roots)?;
        let messages = u64::try_from(messages).ok()?;
        let gc_roots = u64::try_from(gc_roots).ok()?;
        if messages > Self::MESSAGE_MASK || gc_roots > Self::ROOT_MAX {
            return None;
        }
        Some(Self(messages | (gc_roots << Self::ROOT_SHIFT)))
    }

    fn remove(&mut self, messages: usize, gc_roots: usize) {
        let messages = self
            .message_len()
            .checked_sub(messages)
            .expect("inbox message count underflowed");
        let gc_roots = self
            .gc_root_count()
            .checked_sub(gc_roots)
            .expect("inbox GC root count underflowed");
        self.0 = (messages as u64) | ((gc_roots as u64) << Self::ROOT_SHIFT);
    }
}

/// Heap-bearing slots exposed by one on-heap inbox message.
///
/// The residency bit applies to the whole message entry. An off-heap message
/// owns both its payload and any sequential-trace label in its fragment, so
/// neither slot participates in process collection. Keeping the two kinds in
/// one visitor prevents the label from becoming a second mailbox root list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum InboxRootKind {
    /// The queued BEAM message.
    Message,
    /// The arbitrary label carried by a live sequential-trace token.
    SeqTraceLabel,
    /// Abnormal exit reason retained by an accepted signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    SignalExitReason,
    /// Sequential-trace label retained by an accepted exit signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    SignalSeqTraceLabel,
    /// Monitor-down reason retained by an accepted signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    SignalDownReason,
    /// Opaque request identifier retained by an accepted system task.
    #[cfg(feature = "term-heap-kernel-migration")]
    SignalSystemTaskRequestId,
    /// Alias-message payload retained by an accepted signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    SignalAliasMessage,
    /// Sequential-trace label retained by an accepted alias message.
    #[cfg(feature = "term-heap-kernel-migration")]
    SignalAliasSeqTraceLabel,
}

#[cfg(feature = "term-heap-kernel-migration")]
const fn inbox_signal_root_kind(kind: SignalExecutionRootKind) -> InboxRootKind {
    match kind {
        SignalExecutionRootKind::ExitReason => InboxRootKind::SignalExitReason,
        SignalExecutionRootKind::SeqTraceLabel => InboxRootKind::SignalSeqTraceLabel,
        SignalExecutionRootKind::DownReason => InboxRootKind::SignalDownReason,
        SignalExecutionRootKind::SystemTaskRequestId => InboxRootKind::SignalSystemTaskRequestId,
        SignalExecutionRootKind::AliasMessage => InboxRootKind::SignalAliasMessage,
        SignalExecutionRootKind::AliasSeqTraceLabel => InboxRootKind::SignalAliasSeqTraceLabel,
    }
}

/// Proof that one inbox traversal classified every message holder slot.
///
/// Only [`Inbox::visit_roots_mut`] can mint this token. The selected visitor
/// enumerates every resident payload and live label. The legacy visitor also
/// distinguishes detached message fragments and signals from arena roots, so
/// neither collector can claim an empty category without consulting the owning
/// inbox.
#[doc(hidden)]
pub struct InboxFragmentRootAuthority {
    _private: (),
}

impl InboxFragmentRootAuthority {
    /// Retain the exhaustive inbox proof through collection.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// One element of the thread-safe outer staging buffer ([`InboxProducer`]).
///
/// Distinct from [`InboxEntry`] (the inner arrival-ordered deque element)
/// because the staging buffer must remember one extra bit the deque tracks
/// POSITIONALLY: whether a cross-scheduler message is an EEP-76 *priority*
/// message. In the inner deque priority is a positional prefix
/// (`Inbox::prio_count`) with no per-entry tag, so [`InboxEntry::Message`]
/// carries no priority field and the message hot path stays untouched. A staged
/// message, by contrast, has not yet entered the deque, so it carries its
/// priority *intent* here. The owning scheduler consumes that intent during
/// resident publication, after which the positional prefix is authoritative
/// again.
///
/// The overwhelming common case (`stage_message`, an ordinary cross-scheduler
/// send) sets `priority: false`; only an `erlang:send(PrioAlias, Msg,
/// [priority])` that resolves to a sibling scheduler stages `priority: true`.
pub enum StagedEntry {
    /// A staged message with its seq_trace token and EEP-76 priority intent.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Message {
        /// The message term (heap-independent per the producer's off-heap
        /// detach contract).
        term: dreamvm_term::OffHeapTerm,
        /// The three-state seq_trace token attached at stage time.
        token: StagedMsgToken,
        /// `true` when this was staged by the priority-alias cross-scheduler
        /// path (`erlang:send(PrioAlias, Msg, [priority])` resolving to a
        /// sibling); folds via [`Inbox::push_priority_message`].
        priority: bool,
    },
    /// One opaque migration message plan. Payload, optional label, token
    /// metadata, and priority intent have one move-only owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResidentMessage(ResidentStagedMessage),
    /// One destination-built system-task reply message.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResidentSystemTaskReply(ResidentSystemTaskReplyRecipe),
    /// One destination-built selected process-exit trace message.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResidentExitTrace(ResidentExitTraceRecipe),
    /// One selected request and its allocation-complete false reply.
    ///
    /// The fallback remains paired with the admitted stable entry until the
    /// request enters the resident inbox. Queued and pending process state is
    /// authoritative after that handoff.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResidentSystemTaskRequest {
        /// Destination-built request signal.
        signal: Box<StagedSignal>,
        /// Local requester completion, absent for a foreign or dead requester.
        failure: Option<Box<crate::PreparedResidentSignalDelivery>>,
    },
    /// A staged control signal (folds verbatim, arrival-ordered).
    Signal(Box<StagedSignal>),
}

/// One selected request retired before resident-inbox installation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct RetiredSelectedSystemTaskRequest {
    failure: Option<crate::PreparedResidentSignalDelivery>,
    source_drop: std::thread::Result<()>,
}

/// One selected liveness request retired before target-inbox installation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct RetiredSelectedProcessLivenessRequest {
    reply: crate::PreparedResidentSignalDelivery,
    source_drop: std::thread::Result<()>,
}

/// One selected introspection request retired before target-inbox installation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct RetiredSelectedIntrospectRequest {
    reply: crate::PreparedResidentSignalDelivery,
    items: dreamvm_resources::IntrospectItems,
}

/// Request payload whose lifecycle source and completion authority have split.
///
/// This move-only carrier may be destroyed only after the target lease and any
/// producer lock have been restored. Its terminal contains a hostile resource
/// destructor without retracting the already selected reply.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedIntrospectSourceRetirement {
    items: dreamvm_resources::IntrospectItems,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedIntrospectSourceRetirement {
    /// Attempt this source destruction once and retain any panic as data.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.items)))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl RetiredSelectedIntrospectRequest {
    /// Form one retirement after its lifecycle source has been removed.
    ///
    /// Keeping the request items beside the already extracted reply prevents a
    /// user resource destructor from unwinding through the inbox or resident
    /// lock that owned the request. The caller consumes this carrier only after
    /// restoring that authority.
    pub(crate) fn new(
        reply: crate::PreparedResidentSignalDelivery,
        items: dreamvm_resources::IntrospectItems,
    ) -> Self {
        Self { reply, items }
    }

    /// Consume the default reply and contain destruction of its request source.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        std::thread::Result<()>,
    ) {
        let (reply, source) = self.into_reply_and_source();
        (reply, source.retire())
    }

    /// Split the prepared completion from the source which must retire later.
    #[doc(hidden)]
    pub fn into_reply_and_source(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        SelectedIntrospectSourceRetirement,
    ) {
        let Self { reply, items } = self;
        (reply, SelectedIntrospectSourceRetirement { items })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl RetiredSelectedProcessLivenessRequest {
    /// Consume the default-false reply and contained source-drop result.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        std::thread::Result<()>,
    ) {
        (self.reply, self.source_drop)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl RetiredSelectedSystemTaskRequest {
    /// Consume the false-reply authority and contained source-drop result.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        Option<crate::PreparedResidentSignalDelivery>,
        std::thread::Result<()>,
    ) {
        (self.failure, self.source_drop)
    }
}

/// Allocation-complete buffers for the accepted relationship and system-task
/// signals which process exit must settle before retiring a resident.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct PreparedExitSignals {
    pub(crate) relationships: Vec<Signal>,
    pub(crate) system_tasks: Vec<Signal>,
}

/// Failure to reserve the exact accepted-signal exit snapshot.
#[derive(Debug)]
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum PrepareExitError {
    /// The allocator rejected a representable capacity request.
    Allocation(std::collections::TryReserveError),
    /// The exact accepted-entry bound does not fit `usize`.
    CapacityOverflow,
}

/// Rootless queued relationship operation retained for selected owner exit.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectedQueuedExitRelationship {
    Link {
        from: dreamvm_term::Pid,
    },
    Unlink {
        from: dreamvm_term::Pid,
        id: u64,
    },
    UnlinkAck,
    Monitor {
        ref_id: Ref,
        by: dreamvm_term::Pid,
        registered_name: Option<dreamvm_term::AtomIndex>,
    },
    Demonitor,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedQueuedExitRelationship {
    fn from_signal(signal: &Signal) -> Option<Self> {
        match signal {
            Signal::Link { from } => Some(Self::Link { from: from.clone() }),
            Signal::Unlink { from, id } => Some(Self::Unlink {
                from: from.clone(),
                id: *id,
            }),
            Signal::UnlinkAck { .. } => Some(Self::UnlinkAck),
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => Some(Self::Monitor {
                ref_id: ref_id.clone(),
                by: by.clone(),
                registered_name: registered_name.clone(),
            }),
            Signal::Demonitor { .. } => Some(Self::Demonitor),
            _ => None,
        }
    }
}

/// One queued selected system task visible to owner-exit preflight.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedQueuedExitSystemTask {
    pub(crate) request_id: ExecutionWord,
    pub(crate) requester: dreamvm_term::Pid,
    pub(crate) kind: SystemTaskKind,
}

/// Arrival-order publication recipe for queued owner-exit request failures.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedQueuedExitReplyOrder {
    /// One rooted public `SystemTask` failure occupies this position.
    SystemTask,
    /// One rootless liveness or internal CPC failure occupies this position.
    ProcessLiveness,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedQueuedExitSystemTask {
    fn from_signal(signal: &Signal) -> Option<Self> {
        let Signal::SystemTask {
            request_id,
            requester,
            kind,
        } = signal
        else {
            return None;
        };
        Some(Self {
            request_id: request_id.word(),
            requester: requester.clone(),
            kind: kind.clone(),
        })
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl PreparedExitSignals {
    /// Fill the preallocated buffers from the now-sealed inner signal queue.
    pub(crate) fn capture(&mut self, inbox: &Inbox) {
        self.relationships.extend(
            inbox
                .signal_iter()
                .filter(|signal| {
                    matches!(
                        signal,
                        Signal::Link { .. }
                            | Signal::Unlink { .. }
                            | Signal::UnlinkAck { .. }
                            | Signal::Monitor { .. }
                            | Signal::Demonitor { .. }
                    )
                })
                .cloned(),
        );
        self.system_tasks.extend(
            inbox
                .signal_iter()
                .filter(|signal| matches!(signal, Signal::SystemTask { .. }))
                .cloned(),
        );
    }

    /// Consume the captured process-exit signal cohorts.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Vec<Signal>, Vec<Signal>) {
        (self.relationships, self.system_tasks)
    }
}

impl StagedEntry {
    /// Rejoin a retryable request recipe with its durable false reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn restore_selected_system_task_request(
        entry: StagedEntry,
        failure: crate::PreparedResidentSignalDelivery,
    ) -> StagedEntry {
        let StagedEntry::Signal(signal) = entry else {
            unreachable!("a retryable system-task request remains one signal recipe")
        };
        StagedEntry::ResidentSystemTaskRequest {
            signal,
            failure: Some(Box::new(failure)),
        }
    }

    /// Retire an admitted request and recover its false-reply authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn retire_selected_system_task_request(
        self,
    ) -> Result<RetiredSelectedSystemTaskRequest, Self> {
        match self {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok(RetiredSelectedSystemTaskRequest {
                    failure,
                    source_drop,
                })
            }
            entry => Err(entry),
        }
    }

    /// Retire an admitted liveness request and recover its false reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn retire_selected_process_liveness_request(
        self,
    ) -> Result<RetiredSelectedProcessLivenessRequest, Self> {
        if !matches!(
            &self,
            StagedEntry::Signal(signal)
                if matches!(
                    &signal.0,
                    StagedSignalKind::IsProcessAlive { .. }
                        | StagedSignalKind::InternalSystemTask { .. }
                )
        ) {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("liveness retirement preclassified one signal entry")
        };
        let reply = match signal.0 {
            StagedSignalKind::IsProcessAlive { reply }
            | StagedSignalKind::InternalSystemTask { reply, .. } => reply,
            _ => unreachable!("boolean request retirement preclassified its exact variant"),
        };
        Ok(RetiredSelectedProcessLivenessRequest {
            reply,
            source_drop: Ok(()),
        })
    }

    /// Retire an admitted introspection request and recover its default reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn retire_selected_introspect_request(
        self,
    ) -> Result<RetiredSelectedIntrospectRequest, Self> {
        if !matches!(
            &self,
            StagedEntry::Signal(signal)
                if matches!(&signal.0, StagedSignalKind::IntrospectRequest { .. })
        ) {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("introspection retirement preclassified one signal entry")
        };
        let StagedSignalKind::IntrospectRequest {
            items,
            reply,
            observe_self_as_running: _,
        } = signal.0
        else {
            unreachable!("introspection retirement preclassified its exact variant")
        };
        Ok(RetiredSelectedIntrospectRequest::new(reply, items))
    }

    fn assert_detached_root_contract(&self) {
        match self {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Message {
                term,
                token,
                priority,
            } => {
                let _: &dreamvm_term::OffHeapTerm = term;
                let _: &StagedMsgToken = token;
                let _: &bool = priority;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResidentMessage(message) => {
                let _: &ResidentStagedMessage = message;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResidentSystemTaskReply(recipe) => {
                let _: &ResidentSystemTaskReplyRecipe = recipe;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResidentExitTrace(recipe) => {
                let _: &ResidentExitTraceRecipe = recipe;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResidentSystemTaskRequest { signal, failure } => {
                let _: *const Box<StagedSignal> = signal;
                let _: &Option<Box<crate::PreparedResidentSignalDelivery>> = failure;
            }
            Self::Signal(signal) => {
                let _: *const Box<StagedSignal> = signal;
            }
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&StagedMsgToken) = StagedMsgToken::assert_detached_root_contract;
        let _: fn(&StagedSignal) = StagedSignal::assert_detached_root_contract;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
struct StagedSeqTraceToken {
    label: dreamvm_term::OffHeapTerm,
    serial_prev: i64,
    serial_curr: i64,
    send: bool,
    recv: bool,
    print: bool,
    timestamp: bool,
    monotonic_timestamp: bool,
    strict_monotonic_timestamp: bool,
    sender: Option<dreamvm_term::Pid>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl StagedSeqTraceToken {
    fn assert_detached_root_contract(&self) {
        let Self {
            label,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = self;
        let _: &dreamvm_term::OffHeapTerm = label;
        let _: &i64 = serial_prev;
        let _: &i64 = serial_curr;
        let _: &bool = send;
        let _: &bool = recv;
        let _: &bool = print;
        let _: &bool = timestamp;
        let _: &bool = monotonic_timestamp;
        let _: &bool = strict_monotonic_timestamp;
        let _: &Option<dreamvm_term::Pid> = sender;
    }

    fn detach(token: SeqTraceToken) -> Self {
        Self {
            label: dreamvm_term::OffHeapTerm::detach(&token.label),
            serial_prev: token.serial_prev,
            serial_curr: token.serial_curr,
            send: token.send,
            recv: token.recv,
            print: token.print,
            timestamp: token.timestamp,
            monotonic_timestamp: token.monotonic_timestamp,
            strict_monotonic_timestamp: token.strict_monotonic_timestamp,
            sender: token.sender,
        }
    }

    fn into_token(self) -> SeqTraceToken {
        SeqTraceToken {
            label: self.label.into_term(),
            serial_prev: self.serial_prev,
            serial_curr: self.serial_curr,
            send: self.send,
            recv: self.recv,
            print: self.print,
            timestamp: self.timestamp,
            monotonic_timestamp: self.monotonic_timestamp,
            strict_monotonic_timestamp: self.strict_monotonic_timestamp,
            sender: self.sender,
        }
    }
}

/// A detached seq-trace token carried by a staged message.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub struct StagedMsgToken(StagedMsgTokenKind);

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
enum StagedMsgTokenKind {
    Undefined,
    Nil,
    Token(Box<StagedSeqTraceToken>),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl StagedMsgTokenKind {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Undefined | Self::Nil => {}
            Self::Token(token) => {
                let _: *const Box<StagedSeqTraceToken> = token;
            }
        }
        let _: fn(&StagedSeqTraceToken) = StagedSeqTraceToken::assert_detached_root_contract;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl StagedMsgToken {
    fn assert_detached_root_contract(&self) {
        let Self(kind) = self;
        let _: &StagedMsgTokenKind = kind;
        let _: fn(&StagedMsgTokenKind) = StagedMsgTokenKind::assert_detached_root_contract;
    }

    fn detach(token: MsgToken) -> Self {
        Self(match token {
            MsgToken::Undefined => StagedMsgTokenKind::Undefined,
            MsgToken::Nil => StagedMsgTokenKind::Nil,
            MsgToken::Token(token) => {
                StagedMsgTokenKind::Token(Box::new(StagedSeqTraceToken::detach(*token)))
            }
        })
    }

    /// Materialize the process-local token on the receiving owner thread.
    pub fn into_token(self) -> MsgToken {
        match self.0 {
            StagedMsgTokenKind::Undefined => MsgToken::Undefined,
            StagedMsgTokenKind::Nil => MsgToken::Nil,
            StagedMsgTokenKind::Token(token) => MsgToken::Token(Box::new(token.into_token())),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
enum StagedExitReason {
    Normal,
    Abnormal(dreamvm_term::OffHeapTerm),
    Kill,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl StagedExitReason {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Normal | Self::Kill => {}
            Self::Abnormal(reason) => {
                let _: &dreamvm_term::OffHeapTerm = reason;
            }
        }
    }

    fn detach(reason: ExitReason) -> Self {
        match reason {
            ExitReason::Normal => Self::Normal,
            ExitReason::Abnormal(term) => Self::Abnormal(dreamvm_term::OffHeapTerm::detach(&term)),
            ExitReason::Kill => Self::Kill,
        }
    }

    fn from_detached(reason: dreamvm_term::OffHeapTerm) -> Self {
        match reason.as_term().view() {
            ReprView::Atom(atom) if atom.atom().as_str() == "normal" => Self::Normal,
            ReprView::Atom(atom) if atom.atom().as_str() == "kill" => Self::Kill,
            _ => Self::Abnormal(reason),
        }
    }

    fn into_reason(self) -> ExitReason {
        match self {
            Self::Normal => ExitReason::Normal,
            Self::Abnormal(term) => ExitReason::Abnormal(term.into_term()),
            Self::Kill => ExitReason::Kill,
        }
    }
}

#[derive(Debug)]
pub(crate) enum StagedSystemTaskKind {
    GarbageCollect { mode: crate::GcRequest },
    CheckProcessCode { module: dreamvm_term::AtomIndex },
}

impl StagedSystemTaskKind {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::GarbageCollect { mode } => {
                let _: &crate::GcRequest = mode;
            }
            Self::CheckProcessCode { module } => {
                let _: &dreamvm_term::AtomIndex = module;
            }
        }
        let _: fn(&crate::GcRequest) = crate::GcRequest::assert_gc_field_contract;
    }
}

/// A signal whose term payloads use detached transfer representations.
#[derive(Debug)]
pub struct StagedSignal(StagedSignalKind);

/// Selected receiving-owner disposition for one staged signal.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentStagedSignal {
    /// A term-bearing purpose requiring the complete heap transaction.
    Recipe(ResidentSignalPublicationRecipe),
    /// A term-free relationship or control signal.
    Identity(Signal),
}

#[derive(Debug)]
enum StagedSignalKind {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Exit {
        from: dreamvm_term::Pid,
        reason: StagedExitReason,
        link_exit: bool,
        normal_kills: bool,
        trace_token: Option<StagedSeqTraceToken>,
        priority: bool,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    PortExit {
        from: dreamvm_term::Port,
        reason: StagedExitReason,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Down {
        ref_id: Ref,
        object: MonitorObject,
        reason: dreamvm_term::OffHeapTerm,
    },
    Monitor {
        ref_id: Ref,
        by: dreamvm_term::Pid,
        registered_name: Option<dreamvm_term::AtomIndex>,
    },
    Demonitor {
        ref_id: Ref,
    },
    Link {
        from: dreamvm_term::Pid,
    },
    Unlink {
        from: dreamvm_term::Pid,
        id: u64,
    },
    UnlinkAck {
        from: dreamvm_term::Pid,
        id: u64,
    },
    SetGroupLeader {
        new_leader: dreamvm_term::Pid,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    SystemTask {
        request_id: dreamvm_term::OffHeapTerm,
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    AliasMsg {
        alias: dreamvm_term::Ref,
        msg: dreamvm_term::OffHeapTerm,
        token: StagedMsgToken,
        priority: bool,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    Resident(ResidentSignalPublicationRecipe),
    #[cfg(feature = "term-heap-kernel-migration")]
    IsProcessAlive {
        reply: crate::PreparedResidentSignalDelivery,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    ProcessLivenessReply {
        fence: dreamvm_resources::ProcessLivenessReplyFence,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    InternalSystemTask {
        kind: SystemTaskKind,
        reply: crate::PreparedResidentSignalDelivery,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    IntrospectRequest {
        items: dreamvm_resources::IntrospectItems,
        reply: crate::PreparedResidentSignalDelivery,
        observe_self_as_running: bool,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    IntrospectReply {
        fence: dreamvm_resources::ResidentIntrospectReplyFence,
    },
    DeferredMessage {
        id: u64,
    },
}

impl StagedSignalKind {
    fn assert_detached_root_contract(&self) {
        match self {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace_token,
                priority,
            } => {
                let _: &dreamvm_term::Pid = from;
                let _: &StagedExitReason = reason;
                let _: &bool = link_exit;
                let _: &bool = normal_kills;
                let _: &Option<StagedSeqTraceToken> = trace_token;
                let _: &bool = priority;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::PortExit { from, reason } => {
                let _: &dreamvm_term::Port = from;
                let _: &StagedExitReason = reason;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Down {
                ref_id,
                object,
                reason,
            } => {
                let _: &Ref = ref_id;
                let _: &MonitorObject = object;
                let _: &dreamvm_term::OffHeapTerm = reason;
            }
            Self::Monitor {
                ref_id,
                by,
                registered_name,
            } => {
                let _: &Ref = ref_id;
                let _: &dreamvm_term::Pid = by;
                let _: &Option<dreamvm_term::AtomIndex> = registered_name;
            }
            Self::Demonitor { ref_id } => {
                let _: &Ref = ref_id;
            }
            Self::Link { from } => {
                let _: &dreamvm_term::Pid = from;
            }
            Self::Unlink { from, id } | Self::UnlinkAck { from, id } => {
                let _: &dreamvm_term::Pid = from;
                let _: &u64 = id;
            }
            Self::SetGroupLeader { new_leader } => {
                let _: &dreamvm_term::Pid = new_leader;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::SystemTask {
                request_id,
                requester,
                kind,
            } => {
                let _: &dreamvm_term::OffHeapTerm = request_id;
                let _: &dreamvm_term::Pid = requester;
                let _: &StagedSystemTaskKind = kind;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::AliasMsg {
                alias,
                msg,
                token,
                priority,
            } => {
                let _: &dreamvm_term::Ref = alias;
                let _: &dreamvm_term::OffHeapTerm = msg;
                let _: &StagedMsgToken = token;
                let _: &bool = priority;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Resident(recipe) => {
                let _: &ResidentSignalPublicationRecipe = recipe;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::IsProcessAlive { reply } => {
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ProcessLivenessReply { fence } => {
                let _: &dreamvm_resources::ProcessLivenessReplyFence = fence;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::InternalSystemTask { kind, reply } => {
                let _: &SystemTaskKind = kind;
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            } => {
                let _: &dreamvm_resources::IntrospectItems = items;
                let _: &crate::PreparedResidentSignalDelivery = reply;
                let _: &bool = observe_self_as_running;
                let _: fn(&dreamvm_resources::IntrospectItems) =
                    dreamvm_resources::IntrospectItems::assert_detached_root_contract;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::IntrospectReply { fence } => {
                let _: &dreamvm_resources::ResidentIntrospectReplyFence = fence;
            }
            Self::DeferredMessage { id } => {
                let _: &u64 = id;
            }
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&StagedExitReason) = StagedExitReason::assert_detached_root_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&StagedSeqTraceToken) = StagedSeqTraceToken::assert_detached_root_contract;
        let _: fn(&MonitorObject) = MonitorObject::assert_gc_field_contract;
        let _: fn(&StagedSystemTaskKind) = StagedSystemTaskKind::assert_detached_root_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&StagedMsgToken) = StagedMsgToken::assert_detached_root_contract;
    }
}

impl StagedSignal {
    fn assert_detached_root_contract(&self) {
        let Self(kind) = self;
        let _: &StagedSignalKind = kind;
        let _: fn(&StagedSignalKind) = StagedSignalKind::assert_detached_root_contract;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn from_resident_recipe(recipe: ResidentSignalPublicationRecipe) -> Self {
        Self(StagedSignalKind::Resident(recipe))
    }

    /// Reconstitute one temporarily blocked owner-side recipe at producer
    /// front. Only the scheduler's guarded consumer may call this after a
    /// retryable destination rejection.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn from_resident_recipe_for_scheduler(recipe: ResidentSignalPublicationRecipe) -> Self {
        Self::from_resident_recipe(recipe)
    }

    /// Recover either the opaque resident recipe or one structurally term-free
    /// signal. The selected staging enum contains no raw term-bearing arm.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn into_resident_signal(self) -> ResidentStagedSignal {
        match self.0 {
            StagedSignalKind::Resident(recipe) => ResidentStagedSignal::Recipe(recipe),
            StagedSignalKind::IsProcessAlive { reply } => {
                ResidentStagedSignal::Identity(Signal::IsProcessAlive { reply })
            }
            StagedSignalKind::ProcessLivenessReply { fence } => {
                ResidentStagedSignal::Identity(Signal::ProcessLivenessReply { fence })
            }
            StagedSignalKind::InternalSystemTask { kind, reply } => {
                ResidentStagedSignal::Identity(Signal::InternalSystemTask { kind, reply })
            }
            StagedSignalKind::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            } => ResidentStagedSignal::Identity(Signal::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            }),
            StagedSignalKind::IntrospectReply { fence } => {
                ResidentStagedSignal::Identity(Signal::IntrospectReply { fence })
            }
            StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            } => ResidentStagedSignal::Identity(Signal::Monitor {
                ref_id,
                by,
                registered_name,
            }),
            StagedSignalKind::Demonitor { ref_id } => {
                ResidentStagedSignal::Identity(Signal::Demonitor { ref_id })
            }
            StagedSignalKind::Link { from } => {
                ResidentStagedSignal::Identity(Signal::Link { from })
            }
            StagedSignalKind::Unlink { from, id } => {
                ResidentStagedSignal::Identity(Signal::Unlink { from, id })
            }
            StagedSignalKind::UnlinkAck { from, id } => {
                ResidentStagedSignal::Identity(Signal::UnlinkAck { from, id })
            }
            StagedSignalKind::SetGroupLeader { new_leader } => {
                ResidentStagedSignal::Identity(Signal::SetGroupLeader { new_leader })
            }
            StagedSignalKind::DeferredMessage { id } => {
                ResidentStagedSignal::Identity(Signal::DeferredMessage { id })
            }
        }
    }

    /// Move one term-free relationship signal into cross-owner staging.
    ///
    /// # Panics
    ///
    /// Panics if a term-bearing signal reaches this identity-only door. Those
    /// signals require a typed detached cohort and destination installation.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn from_identity_signal(signal: Signal) -> Self {
        Self(match signal {
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            },
            Signal::Demonitor { ref_id } => StagedSignalKind::Demonitor { ref_id },
            Signal::Link { from } => StagedSignalKind::Link { from },
            Signal::Unlink { from, id } => StagedSignalKind::Unlink { from, id },
            Signal::UnlinkAck { from, id } => StagedSignalKind::UnlinkAck { from, id },
            Signal::SetGroupLeader { new_leader } => {
                StagedSignalKind::SetGroupLeader { new_leader }
            }
            Signal::IsProcessAlive { reply } => StagedSignalKind::IsProcessAlive { reply },
            Signal::ProcessLivenessReply { fence } => {
                StagedSignalKind::ProcessLivenessReply { fence }
            }
            Signal::InternalSystemTask { kind, reply } => {
                StagedSignalKind::InternalSystemTask { kind, reply }
            }
            Signal::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            } => StagedSignalKind::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            },
            Signal::IntrospectReply { fence } => StagedSignalKind::IntrospectReply { fence },
            Signal::DeferredMessage { id } => StagedSignalKind::DeferredMessage { id },
            Signal::Exit { .. }
            | Signal::PortExit { .. }
            | Signal::Down { .. }
            | Signal::SystemTask { .. }
            | Signal::AliasMsg { .. } => {
                panic!("a term-bearing signal requires typed detached staging")
            }
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn detach(signal: Signal) -> Self {
        Self(match signal {
            Signal::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace_token,
                priority,
            } => StagedSignalKind::Exit {
                from,
                reason: StagedExitReason::detach(reason),
                link_exit,
                normal_kills,
                trace_token: trace_token.map(StagedSeqTraceToken::detach),
                priority,
            },
            Signal::PortExit { from, reason } => StagedSignalKind::PortExit {
                from,
                reason: StagedExitReason::detach(reason),
            },
            Signal::Down {
                ref_id,
                object,
                reason,
            } => StagedSignalKind::Down {
                ref_id,
                object,
                reason: dreamvm_term::OffHeapTerm::detach(&reason),
            },
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            },
            Signal::Demonitor { ref_id } => StagedSignalKind::Demonitor { ref_id },
            Signal::Link { from } => StagedSignalKind::Link { from },
            Signal::Unlink { from, id } => StagedSignalKind::Unlink { from, id },
            Signal::UnlinkAck { from, id } => StagedSignalKind::UnlinkAck { from, id },
            Signal::SetGroupLeader { new_leader } => {
                StagedSignalKind::SetGroupLeader { new_leader }
            }
            Signal::SystemTask {
                request_id,
                requester,
                kind,
            } => StagedSignalKind::SystemTask {
                request_id: dreamvm_term::OffHeapTerm::detach(&request_id),
                requester,
                kind: match kind {
                    SystemTaskKind::GarbageCollect { mode } => {
                        StagedSystemTaskKind::GarbageCollect { mode }
                    }
                    SystemTaskKind::CheckProcessCode { module } => {
                        StagedSystemTaskKind::CheckProcessCode { module }
                    }
                },
            },
            Signal::AliasMsg {
                alias,
                msg,
                token,
                priority,
            } => StagedSignalKind::AliasMsg {
                alias,
                msg: dreamvm_term::OffHeapTerm::detach(&msg),
                token: StagedMsgToken::detach(token),
                priority,
            },
            Signal::DeferredMessage { id } => StagedSignalKind::DeferredMessage { id },
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn exit_detached(
        from: dreamvm_term::Pid,
        reason: dreamvm_term::OffHeapTerm,
        link_exit: bool,
        priority: bool,
    ) -> Self {
        Self(StagedSignalKind::Exit {
            from,
            reason: StagedExitReason::from_detached(reason),
            link_exit,
            normal_kills: false,
            trace_token: None,
            priority,
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn down_detached(
        ref_id: Ref,
        object: MonitorObject,
        reason: dreamvm_term::OffHeapTerm,
    ) -> Self {
        Self(StagedSignalKind::Down {
            ref_id,
            object,
            reason,
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn system_task_detached(
        request_id: dreamvm_term::OffHeapTerm,
        requester: dreamvm_term::Pid,
        kind: SystemTaskKind,
    ) -> Self {
        let kind = match kind {
            SystemTaskKind::GarbageCollect { mode } => {
                StagedSystemTaskKind::GarbageCollect { mode }
            }
            SystemTaskKind::CheckProcessCode { module } => {
                StagedSystemTaskKind::CheckProcessCode { module }
            }
        };
        Self(StagedSignalKind::SystemTask {
            request_id,
            requester,
            kind,
        })
    }

    /// Materialize the raw signal on the receiving owner thread.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn into_signal(self) -> Signal {
        match self.0 {
            StagedSignalKind::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace_token,
                priority,
            } => Signal::Exit {
                from,
                reason: reason.into_reason(),
                link_exit,
                normal_kills,
                trace_token: trace_token.map(StagedSeqTraceToken::into_token),
                priority,
            },
            StagedSignalKind::PortExit { from, reason } => Signal::PortExit {
                from,
                reason: reason.into_reason(),
            },
            StagedSignalKind::Down {
                ref_id,
                object,
                reason,
            } => Signal::Down {
                ref_id,
                object,
                reason: reason.into_term(),
            },
            StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            } => Signal::Monitor {
                ref_id,
                by,
                registered_name,
            },
            StagedSignalKind::Demonitor { ref_id } => Signal::Demonitor { ref_id },
            StagedSignalKind::Link { from } => Signal::Link { from },
            StagedSignalKind::Unlink { from, id } => Signal::Unlink { from, id },
            StagedSignalKind::UnlinkAck { from, id } => Signal::UnlinkAck { from, id },
            StagedSignalKind::SetGroupLeader { new_leader } => {
                Signal::SetGroupLeader { new_leader }
            }
            StagedSignalKind::SystemTask {
                request_id,
                requester,
                kind,
            } => Signal::SystemTask {
                request_id: request_id.into_term(),
                requester,
                kind: match kind {
                    StagedSystemTaskKind::GarbageCollect { mode } => {
                        SystemTaskKind::GarbageCollect { mode }
                    }
                    StagedSystemTaskKind::CheckProcessCode { module } => {
                        SystemTaskKind::CheckProcessCode { module }
                    }
                },
            },
            StagedSignalKind::AliasMsg {
                alias,
                msg,
                token,
                priority,
            } => Signal::AliasMsg {
                alias,
                msg: msg.into_term(),
                token: token.into_token(),
                priority,
            },
            StagedSignalKind::DeferredMessage { id } => Signal::DeferredMessage { id },
        }
    }
}

// ---------------------------------------------------------------------------
// InboxProducer -- the thread-safe outer staging buffer (ADR 0022)
// ---------------------------------------------------------------------------

/// The producer end of an [`Inbox`]: a thread-safe staging buffer any sender on
/// any scheduler can enqueue into WITHOUT `&mut` on the owning scheduler's
/// `ProcessTable`.
///
/// This is the decoupling of message DELIVERY from scheduler PLACEMENT. The
/// owning scheduler (the single consumer) folds the staged entries into the
/// inner arrival-ordered deque via [`Inbox::ingest`] before each receive scan /
/// signal drain; the handle (`Arc<InboxProducer>`) is STABLE across migration,
/// so a sender holding a clone keeps enqueuing into the same buffer regardless
/// of which scheduler currently owns the process. That stability is what makes
/// cross-table migration FIFO-safe by construction: one ordered queue, one
/// consumer, no second delivery path.
///
/// First cut: `Mutex<Vec<InboxEntry>>` (mirroring the existing per-scheduler
/// `cross_sched::Channel`). A lock-free MPSC swap behind this same boundary is
/// a later, loom-gated change that needs no DREAM-side `unsafe`. The staging
/// buffer is `Send + Sync` because every staged migration value has one
/// move-only detached owner; the legacy path uses
/// [`dreamvm_term::OffHeapTerm`]. The consumer may create resident words only
/// through its exact destination heap transaction.
///
/// Producers must detach every heap-carried value before staging it, so the
/// staged entry is independent of the sender's heap across the hop.
pub struct InboxProducer {
    /// Newly-arrived entries awaiting the consumer's next [`Inbox::ingest`], in
    /// producer-arrival (lock-acquisition) order.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    staged: Mutex<Vec<StagedEntry>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    staged: Mutex<OwnedBatchQueue<StagedEntry>>,
    /// Count of staged entries, maintained UNDER `staged`'s lock. Once this
    /// producer is initialized, [`Self::take_staged`] reads the count before
    /// locking so an empty staging buffer returns after one atomic load.
    staged_len: AtomicUsize,
    /// Staged messages awaiting the owning scheduler's next fold.
    staged_messages: AtomicUsize,
    /// Staged signals awaiting the owning scheduler's next fold.
    staged_signals: AtomicUsize,
    /// Set when the owner begins exit. Relationship admission checks this under
    /// the staging lock, serializing admission with exit cleanup.
    closed: AtomicBool,
    /// NIF sends that won admission but have not published their payload yet.
    ///
    /// A reservation lets the caller emit the ordinary send trace before the
    /// payload becomes visible without holding `staged` across trace routing
    /// (the tracer may itself be this inbox). Exit closes admission and waits
    /// for this count to reach zero before taking the staged queue.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    nif_send_reservations: AtomicUsize,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    nif_send_reservations_drained: Condvar,
}

/// One allocation-complete selected signal entry awaiting its exact producer.
///
/// The signal box and queue seal are both owned before a source process claims
/// Directory Closing. Deferred exit-reason replacement may still rewrite the
/// typed recipe in place; publication only moves this prepared entry into the
/// producer queue.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedResidentSignalBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete system-task reply entry awaiting its producer.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedResidentSystemTaskReplyBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete exit-trace entry awaiting its stable producer.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedResidentExitTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentExitTraceBatch {
    /// Prepare one destination-built exit trace without touching its tracer.
    #[doc(hidden)]
    pub fn try_new(
        reason: OwnedTerm,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Result<Self, ResidentExitTraceRecipeFailure> {
        let recipe = ResidentExitTraceRecipe::new(reason, tracee, timestamp);
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                let reason = recipe.into_reason();
                return Err(ResidentExitTraceRecipeFailure { reason });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentExitTrace(recipe)),
            batch,
        })
    }

    pub(crate) fn owns_selected_owner_exit_reason(&self) -> bool {
        matches!(self.entry, Some(StagedEntry::ResidentExitTrace(_)))
    }

    pub(crate) fn replace_selected_owner_exit_reason(&mut self, reason: OwnedTerm) {
        let Some(StagedEntry::ResidentExitTrace(recipe)) = self.entry.as_mut() else {
            unreachable!("one prepared exit trace retains one reason recipe")
        };
        drop(core::mem::replace(&mut recipe.reason, reason));
    }

    fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentSystemTaskReplyBatch {
    /// Prepare one destination-built reply without touching its requester.
    #[doc(hidden)]
    pub fn try_new(
        request_id: OwnedTerm,
        kind: &SystemTaskKind,
        result: bool,
    ) -> Result<Self, ResidentSystemTaskReplyRecipeFailure> {
        let recipe = ResidentSystemTaskReplyRecipe::try_new(request_id, kind, result)?;
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                let request_id = recipe.into_request_id();
                return Err(ResidentSystemTaskReplyRecipeFailure { request_id });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(recipe)),
            batch,
        })
    }

    fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentSignalBatch {
    /// Recover the unpublished signal entry for an outer abort transaction.
    ///
    /// No destination lock has adopted this batch. Returning the entry lets
    /// the owner settle request fallbacks before any payload is destroyed.
    pub(crate) fn into_uncommitted_entry(mut self) -> Option<StagedEntry> {
        self.entry.take()
    }

    /// Prepare one resident signal recipe without touching its destination.
    pub(crate) fn try_recipe(
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<Self, std::collections::TryReserveError> {
        let entry = StagedEntry::Signal(Box::new(StagedSignal::from_resident_recipe(recipe)));
        let batch = PreparedOwnedBatch::try_with_capacity(1)?;
        Ok(Self {
            entry: Some(entry),
            batch,
        })
    }

    /// Prepare one request which keeps its false reply until inbox install.
    pub(crate) fn try_system_task_request(
        recipe: ResidentSignalPublicationRecipe,
        failure: Option<crate::PreparedResidentSignalDelivery>,
    ) -> Result<Self, std::collections::TryReserveError> {
        let entry = StagedEntry::ResidentSystemTaskRequest {
            signal: Box::new(StagedSignal::from_resident_recipe(recipe)),
            failure: failure.map(Box::new),
        };
        let batch = PreparedOwnedBatch::try_with_capacity(1)?;
        Ok(Self {
            entry: Some(entry),
            batch,
        })
    }

    /// Prepare one rootless identity signal without touching its destination.
    pub(crate) fn try_identity(signal: Signal) -> Result<Self, std::collections::TryReserveError> {
        let entry = StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal)));
        let batch = PreparedOwnedBatch::try_with_capacity(1)?;
        Ok(Self {
            entry: Some(entry),
            batch,
        })
    }

    /// Mark the unique stable liveness reply as a live-target answer.
    pub(crate) fn mark_process_liveness_alive(&mut self) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared liveness reply retains one identity signal")
        };
        let StagedSignalKind::ProcessLivenessReply { fence } = &mut signal.0 else {
            unreachable!("a prepared liveness reply retains its exact fence")
        };
        fence.mark_alive();
    }

    /// Replace the default-`undefined` introspection reply with the unique
    /// detached snapshot selected by target service.
    pub(crate) fn select_introspect_result(&mut self, result: dreamvm_term::DetachedTerm) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared introspection reply retains one identity signal")
        };
        let StagedSignalKind::IntrospectReply { fence } = &mut signal.0 else {
            unreachable!("a prepared introspection reply retains its exact fence")
        };
        fence.select_result(result);
    }

    pub(crate) fn owns_selected_owner_exit_reason(&self) -> bool {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_ref() else {
            unreachable!("a prepared signal batch retains one signal entry")
        };
        match &signal.0 {
            StagedSignalKind::Resident(recipe) => recipe.owns_selected_owner_exit_reason(),
            _ => false,
        }
    }

    pub(crate) fn replace_selected_owner_exit_reason(&mut self, roots: OwnedTermCohort) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared signal batch retains one signal entry")
        };
        let StagedSignalKind::Resident(recipe) = &mut signal.0 else {
            unreachable!("an owner-reason publication retains one resident recipe")
        };
        recipe.replace_selected_owner_exit_reason(roots);
    }

    fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        if let Err(entry) = self.batch.try_push_prepared(entry) {
            self.entry = Some(entry);
            return Err(self);
        }
        Ok(self.batch)
    }

    /// Retire a rejected request and recover its already prepared false reply.
    pub(crate) fn retire_system_task_request(
        mut self,
    ) -> Result<RetiredSelectedSystemTaskRequest, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        match entry {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok(RetiredSelectedSystemTaskRequest {
                    failure,
                    source_drop,
                })
            }
            entry => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire a rejected liveness request and recover its default-false reply.
    pub(crate) fn retire_process_liveness_request(
        mut self,
    ) -> Result<RetiredSelectedProcessLivenessRequest, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        match entry.retire_selected_process_liveness_request() {
            Ok(retired) => Ok(retired),
            Err(entry) => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire a rejected introspection request and recover its default reply.
    pub(crate) fn retire_introspect_request(
        mut self,
    ) -> Result<RetiredSelectedIntrospectRequest, Self> {
        let Some(entry) = self.entry.take() else {
            return Err(self);
        };
        match entry.retire_selected_introspect_request() {
            Ok(retired) => Ok(retired),
            Err(entry) => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }
}

/// One producer admission held while its paired wake becomes durable.
///
/// The signal remains private until the caller commits its allocation-complete
/// wake. Dropping an uncommitted admission releases the producer lock before
/// destroying the detached signal batch.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedResidentSignalCommit<'producer> {
    producer: &'producer InboxProducer,
    staged: Option<std::sync::MutexGuard<'producer, OwnedBatchQueue<StagedEntry>>>,
    batch: Option<PreparedOwnedBatch<StagedEntry>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentSignalCommit<'_> {
    /// Abort an admitted signal before its paired wake becomes durable.
    ///
    /// The producer lock is released before ownership of the intact entries is
    /// returned, so request retirement and user payload destruction happen
    /// outside the admission critical section.
    pub(crate) fn abort(mut self) -> Vec<StagedEntry> {
        let batch = self.batch.take();
        drop(self.staged.take());
        batch.map_or_else(Vec::new, PreparedOwnedBatch::into_entries)
    }

    /// Publish the signal after its paired wake has committed.
    pub(crate) fn commit(mut self) {
        let Some(batch) = self.batch.take() else {
            return;
        };
        let Some(staged) = self.staged.as_mut() else {
            drop(batch);
            return;
        };
        staged.commit_prepared(batch);
        self.producer.staged_signals.fetch_add(1, Ordering::Release);
        self.producer.staged_len.fetch_add(1, Ordering::Release);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PreparedResidentSignalCommit<'_> {
    fn drop(&mut self) {
        drop(self.staged.take());
        drop(self.batch.take());
    }
}

/// One producer admission held while a prepared reply wake becomes durable.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedResidentSystemTaskReplyCommit<'producer> {
    producer: &'producer InboxProducer,
    staged: Option<std::sync::MutexGuard<'producer, OwnedBatchQueue<StagedEntry>>>,
    batch: Option<PreparedOwnedBatch<StagedEntry>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentSystemTaskReplyCommit<'_> {
    pub(crate) fn commit(mut self) {
        let Some(batch) = self.batch.take() else {
            return;
        };
        let Some(staged) = self.staged.as_mut() else {
            drop(batch);
            return;
        };
        staged.commit_prepared(batch);
        self.producer
            .staged_messages
            .fetch_add(1, Ordering::Release);
        self.producer.staged_len.fetch_add(1, Ordering::Release);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PreparedResidentSystemTaskReplyCommit<'_> {
    fn drop(&mut self) {
        drop(self.staged.take());
        drop(self.batch.take());
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl StagedSignal {
    fn is_resident_recipe(&self) -> bool {
        matches!(self.0, StagedSignalKind::Resident(_))
    }
}

/// One owner-side FIFO drain which keeps later producers behind its front.
///
/// The guard takes the admitted batch while retaining the producer lock. A
/// temporary destination failure can therefore restore the current entry and
/// untouched suffix without allocating and without letting a later arrival
/// overtake either. Successful entries are retired from the guard one at a
/// time. An unreturnable source failure explicitly retires the suffix before
/// the destination enters its fatal terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct GuardedResidentStagedDrain<'producer> {
    producer: &'producer InboxProducer,
    staged: std::sync::MutexGuard<'producer, OwnedBatchQueue<StagedEntry>>,
    drain: Option<OwnedBatchDrain<StagedEntry>>,
    remaining_messages: usize,
    remaining_signals: usize,
}

/// One unwind-safe staged front claim.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct GuardedResidentStagedFront<'drain, 'producer> {
    drain: &'drain mut GuardedResidentStagedDrain<'producer>,
    entry: Option<StagedEntry>,
    is_message: bool,
}

/// Prepared rootless publication which restores its claimed source on unwind.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct GuardedResidentRootlessStagedPublication<'drain, 'producer> {
    front: Option<GuardedResidentStagedFront<'drain, 'producer>>,
    publication: Option<PrevalidatedResidentSignalPublication>,
    #[cfg(test)]
    reject_postcommit: bool,
}

/// Result of reserving one guarded rootless producer front.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentRootlessStagedFrontPreparation<'drain, 'producer> {
    /// The source and destination reservation remain joined until publication.
    Prepared(GuardedResidentRootlessStagedPublication<'drain, 'producer>),
    /// A rooted source remains armed at the exact FIFO front.
    Rooted(GuardedResidentStagedFront<'drain, 'producer>),
    /// A permanent reservation or validation failure retains the exact front.
    Fatal(GuardedResidentStagedFront<'drain, 'producer>),
}

/// Armed rooted publication which restores its exact producer front on drop.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct GuardedResidentStagedPublication<'drain, 'producer> {
    front: Option<GuardedResidentStagedFront<'drain, 'producer>>,
    publication: Option<PrevalidatedResidentStagedPublication>,
}

/// Result of prevalidating one rooted stable-producer front.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentStagedFrontPreparation<'drain, 'producer> {
    Prepared(GuardedResidentStagedPublication<'drain, 'producer>),
    Retry(GuardedResidentStagedFront<'drain, 'producer>),
    Fatal(GuardedResidentStagedFront<'drain, 'producer>),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl GuardedResidentStagedFront<'_, '_> {
    fn is_rootless_identity(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::Signal(signal)) if !signal.is_resident_recipe()
        )
    }

    /// Whether this exact FIFO front is one selected introspection request.
    ///
    /// The owner samples this scalar classification before destination
    /// publication. After the request commits, dropping the enclosing guarded
    /// drain restores the untouched producer suffix, which gives the request
    /// the same message-queue cutoff OTP applies at `PROCESS_INFO`.
    #[must_use]
    #[doc(hidden)]
    pub fn is_selected_introspect_request(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::Signal(signal))
                if matches!(&signal.0, StagedSignalKind::IntrospectRequest { .. })
        )
    }

    /// Retire a selected request which cannot run under a native holder.
    ///
    /// The request never entered the resident inbox, so its paired false reply
    /// remains the sole completion authority.
    #[doc(hidden)]
    pub fn retire_selected_system_task_request(
        mut self,
    ) -> Result<RetiredSelectedSystemTaskRequest, Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                self.commit();
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok(RetiredSelectedSystemTaskRequest {
                    failure,
                    source_drop,
                })
            }
            entry => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire a selected introspection request which cannot run here.
    ///
    /// The prepared default reply is separated before the item source can run
    /// user resource destructors. The caller must restore the producer lock by
    /// dropping the enclosing drain before publishing or retiring either half.
    #[doc(hidden)]
    pub fn retire_selected_introspect_request(
        mut self,
    ) -> Result<RetiredSelectedIntrospectRequest, Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry.retire_selected_introspect_request() {
            Ok(retired) => {
                self.commit();
                Ok(retired)
            }
            Err(entry) => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    fn take_rootless_identity_after_prevalidation(&mut self) -> Signal {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        let StagedEntry::Signal(signal) = entry else {
            unreachable!("the prevalidated rootless source remains a signal")
        };
        let ResidentStagedSignal::Identity(signal) = signal.into_resident_signal() else {
            unreachable!("the prevalidated rootless source remains identity-only")
        };
        signal
    }

    /// Commit a successfully installed and published source.
    fn commit(self) {
        assert!(
            self.entry.is_none(),
            "a staged front cannot commit before source transit"
        );
        if self.is_message {
            self.drain.remaining_messages = self
                .drain
                .remaining_messages
                .checked_sub(1)
                .expect("one committed message was counted in the guarded drain");
        } else {
            self.drain.remaining_signals = self
                .drain
                .remaining_signals
                .checked_sub(1)
                .expect("one committed signal was counted in the guarded drain");
        }
    }

    /// Seal admission and retire the current source plus untouched suffix.
    pub fn seal_admission_and_retire(mut self) -> Vec<StagedEntry> {
        let current = self
            .entry
            .take()
            .expect("fatal containment retains its current source");
        self.drain
            .seal_admission_and_retire_current_and_suffix(current)
    }

    /// Seal admission after the installer has irreversibly retired the source.
    pub fn seal_admission_after_source_transit(self) -> Vec<StagedEntry> {
        assert!(
            self.entry.is_none(),
            "source transit begins only after the guarded source moves"
        );
        self.drain.seal_admission_and_retire_suffix()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl GuardedResidentRootlessStagedPublication<'_, '_> {
    /// Publish the prevalidated identity signal and retire its exact source.
    ///
    /// A rejected postcommit conversion returns the still-armed transaction.
    /// Dropping that transaction restores the source at the producer front.
    pub fn publish_into(mut self, inbox: &mut Inbox) -> Result<bool, Self> {
        #[cfg(test)]
        if self.reject_postcommit {
            return Err(self);
        }
        let publication = self
            .publication
            .take()
            .expect("an armed rootless transaction retains one publication");
        let postcommit = match publication.into_rootless_scheduler_postcommit() {
            Ok(postcommit) => postcommit,
            Err(publication) => {
                self.publication = Some(publication);
                return Err(self);
            }
        };
        let retired = inbox
            .prepare_scheduler_resident_inbox_postcommit(postcommit)
            .publish();
        self.front
            .take()
            .expect("an armed rootless transaction retains its source claim")
            .commit();
        Ok(retired)
    }

    /// Seal admission after a postcommit conversion rejects the exact source.
    pub fn seal_admission_and_retire(mut self) -> Vec<StagedEntry> {
        let publication = self
            .publication
            .take()
            .expect("an armed rootless transaction retains one publication");
        let entry = publication.into_identity_staged_entry();
        let mut front = self
            .front
            .take()
            .expect("an armed rootless transaction retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one failed rootless transaction restores exactly one source"
        );
        front.seal_admission_and_retire()
    }

    #[cfg(test)]
    fn force_postcommit_rejection_for_test(&mut self) {
        self.reject_postcommit = true;
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl GuardedResidentStagedPublication<'_, '_> {
    /// Lend the prevalidated carrier to the one destination installer.
    pub fn take_publication(&mut self) -> PrevalidatedResidentStagedPublication {
        self.publication
            .take()
            .expect("an armed rooted transaction retains one publication")
    }

    /// Restore a retryable installer result to the still-guarded FIFO front.
    pub fn restore_retry(&mut self, entry: StagedEntry) {
        let front = self
            .front
            .as_mut()
            .expect("an armed rooted transaction retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one rooted retry restores exactly one source"
        );
    }

    /// Commit a successfully installed source.
    pub fn commit(mut self) {
        assert!(
            self.publication.is_none(),
            "rooted publication commits only after installation"
        );
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .commit();
    }

    /// Seal admission after one-way source transit rejected.
    pub fn seal_admission_after_source_transit(mut self) -> Vec<StagedEntry> {
        assert!(
            self.publication.is_none(),
            "source transit follows consumption by the installer"
        );
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .seal_admission_after_source_transit()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for GuardedResidentStagedPublication<'_, '_> {
    fn drop(&mut self) {
        let Some(publication) = self.publication.take() else {
            return;
        };
        let entry = publication.into_staged_entry();
        let front = self
            .front
            .as_mut()
            .expect("an armed rooted publication retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one rooted transaction restores exactly one source"
        );
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for GuardedResidentRootlessStagedPublication<'_, '_> {
    fn drop(&mut self) {
        let Some(publication) = self.publication.take() else {
            return;
        };
        let entry = publication.into_identity_staged_entry();
        let front = self
            .front
            .as_mut()
            .expect("an armed rootless publication retains its source claim");
        assert!(
            front.entry.replace(entry).is_none(),
            "one rootless transaction restores exactly one source"
        );
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for GuardedResidentStagedFront<'_, '_> {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            let drain = self
                .drain
                .drain
                .as_mut()
                .expect("an active guarded front retains its source drain");
            if let Err(entry) = drain.restore_front(entry) {
                // The front typestate proves the iterator has one empty slot.
                // Do not run an arbitrary entry destructor while unwinding
                // under the producer mutex if that invariant is corrupted.
                std::mem::forget(entry);
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'producer> GuardedResidentStagedDrain<'producer> {
    /// Seal producer admission while retaining every previously admitted
    /// source in this guarded FIFO.
    ///
    /// Owner-exit preparation uses this before installing the prefix under its
    /// complete holder inventory. A later producer therefore observes closure,
    /// while unwind still restores every unconsumed source through this
    /// guard's ordinary drop path.
    pub fn seal_admission(&mut self) {
        self.producer.closed.store(true, Ordering::Relaxed);
    }

    /// Claim the next exact FIFO entry while retaining unwind restoration.
    pub fn claim_front<'drain>(
        &'drain mut self,
    ) -> Option<GuardedResidentStagedFront<'drain, 'producer>> {
        let entry = self.drain.as_mut()?.next()?;
        let is_message = matches!(
            entry,
            StagedEntry::ResidentMessage(_)
                | StagedEntry::ResidentSystemTaskReply(_)
                | StagedEntry::ResidentExitTrace(_)
        );
        Some(GuardedResidentStagedFront {
            drain: self,
            entry: Some(entry),
            is_message,
        })
    }

    /// Seal producer admission and move the current source and suffix out.
    fn seal_admission_and_retire_current_and_suffix(
        &mut self,
        current: StagedEntry,
    ) -> Vec<StagedEntry> {
        self.producer.closed.store(true, Ordering::Relaxed);
        let mut retired = Vec::with_capacity(
            self.drain
                .as_ref()
                .map_or(1, |drain| drain.len().saturating_add(1)),
        );
        retired.push(current);
        if let Some(drain) = self.drain.take() {
            retired.extend(drain);
        }
        self.remaining_messages = 0;
        self.remaining_signals = 0;
        retired
    }

    fn seal_admission_and_retire_suffix(&mut self) -> Vec<StagedEntry> {
        self.producer.closed.store(true, Ordering::Relaxed);
        let retired = self.drain.take().map_or_else(Vec::new, Iterator::collect);
        self.remaining_messages = 0;
        self.remaining_signals = 0;
        retired
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for GuardedResidentStagedDrain<'_> {
    fn drop(&mut self) {
        if let Some(drain) = self.drain.take() {
            if let Err(drain) = self.staged.restore_front(drain) {
                // This guard retains the producer mutex from drain to restore,
                // so no writer can refill the destination. Preserve unwind
                // containment rather than destroying entries under the lock
                // if the generic queue invariant is nevertheless corrupted.
                std::mem::forget(drain);
            }
        }
        self.producer
            .staged_messages
            .store(self.remaining_messages, Ordering::Release);
        self.producer
            .staged_signals
            .store(self.remaining_signals, Ordering::Release);
        self.producer.staged_len.store(
            self.remaining_messages
                .checked_add(self.remaining_signals)
                .expect("the guarded staged census fits usize"),
            Ordering::Release,
        );
    }
}

impl InboxProducer {
    /// Whether one admitted stable-producer entry awaits owner consumption.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_staged(&self) -> bool {
        self.staged_len.load(Ordering::Acquire) != 0
    }

    /// Compile-time ownership contract for the cross-scheduler staging owner.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            staged,
            staged_len,
            staged_messages,
            staged_signals,
            closed,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            nif_send_reservations,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            nif_send_reservations_drained,
        } = self;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Mutex<Vec<StagedEntry>> = staged;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Mutex<OwnedBatchQueue<StagedEntry>> = staged;
        let _: &AtomicUsize = staged_len;
        let _: &AtomicUsize = staged_messages;
        let _: &AtomicUsize = staged_signals;
        let _: &AtomicBool = closed;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &AtomicUsize = nif_send_reservations;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Condvar = nif_send_reservations_drained;
        let _: fn(&StagedEntry) = StagedEntry::assert_detached_root_contract;
    }

    /// A fresh, empty producer handle.
    fn new(closed: bool) -> Arc<Self> {
        Arc::new(Self {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            staged: Mutex::new(Vec::new()),
            #[cfg(feature = "term-heap-kernel-migration")]
            staged: Mutex::new(OwnedBatchQueue::new()),
            staged_len: AtomicUsize::new(0),
            staged_messages: AtomicUsize::new(0),
            staged_signals: AtomicUsize::new(0),
            closed: AtomicBool::new(closed),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            nif_send_reservations: AtomicUsize::new(0),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            nif_send_reservations_drained: Condvar::new(),
        })
    }

    /// Shared inert producer used when closure wins before lazy publication.
    ///
    /// Its staging methods discard late ordinary work after observing
    /// `closed`, so sharing it cannot mix state between dead inboxes.
    fn permanently_closed() -> Arc<Self> {
        static CLOSED: OnceLock<Arc<InboxProducer>> = OnceLock::new();
        Arc::clone(CLOSED.get_or_init(|| InboxProducer::new(true)))
    }

    /// Stage a message for the owning process. Arrival order among concurrent
    /// producers is the lock-acquisition order (the `Mutex` serialises them),
    /// which is the order [`Inbox::ingest`] folds them into the inner deque.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_message(&self, term: Term, token: Option<Box<SeqTraceToken>>) {
        self.stage_message_prio(term, token, false)
    }

    /// Stage a *priority* message (EEP-76) for the owning process: the
    /// cross-scheduler counterpart of [`Inbox::push_priority_message`]. Used when
    /// an `erlang:send(PrioAlias, Msg, [priority])` resolves to a target owned by
    /// a sibling scheduler; the priority intent is carried on the staged entry
    /// and honoured at [`Inbox::ingest`] fold time. Ordinary sends use
    /// [`Self::stage_message`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_priority_message(&self, term: Term, token: Option<Box<SeqTraceToken>>) {
        self.stage_message_prio(term, token, true)
    }

    /// Stage a message with an explicit EEP-76 priority intent. Arrival order
    /// among concurrent producers is the lock-acquisition order (the `Mutex`
    /// serialises them), which is the order [`Inbox::ingest`] folds them into the
    /// inner deque.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn stage_message_prio(&self, term: Term, token: Option<Box<SeqTraceToken>>, priority: bool) {
        // The boxed-`Option` staging callers carry only the installable subset
        // (`Some` -> INSTALL, `None` -> PRESERVE); project onto that two-state
        // slice of [`MsgToken`]. Three-state callers (a tokenless cross-scheduler
        // USER send that must RESET) go through [`Self::stage_message_token`].
        self.stage_message_token(term, MsgToken::from_opt_boxed(token), priority);
    }

    /// Stage a message carrying the full three-state [`MsgToken`] (INSTALL /
    /// RESET / PRESERVE) with an explicit EEP-76 priority intent.
    ///
    /// This is the three-state-aware cross-scheduler staging door: unlike
    /// [`Self::stage_message`] (whose `Option<Box<SeqTraceToken>>` collapses a
    /// tokenless send to `am_undefined` / PRESERVE), it carries `MsgToken::Nil`
    /// (RESET) intact, so a tokenless USER send routed to a sibling scheduler
    /// resets the receiver's active token exactly as the resident `N = 1` path
    /// does. Arrival order among concurrent producers is the lock-acquisition
    /// order the `Mutex` serialises.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_message_token(&self, term: Term, token: MsgToken, priority: bool) {
        let _ = self.try_stage_message_token(term, token, priority);
    }

    /// Stage a message and report whether owner exit admitted it.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn try_stage_message_token(
        &self,
        term: Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        self.stage_detached_message_token(dreamvm_term::OffHeapTerm::detach(&term), token, priority)
    }

    /// Reserve one NIF-send admission slot while the target is still alive.
    ///
    /// The caller emits its ordinary process trace after this succeeds and then
    /// commits the payload. The staging mutex is deliberately released between
    /// those steps: a process is allowed to trace to the receiver itself.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn reserve_nif_send(self: &Arc<Self>) -> Option<NifSendReservation> {
        let _guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            return None;
        }
        let reservations = self.nif_send_reservations.load(Ordering::Relaxed);
        let next = reservations.checked_add(1)?;
        self.nif_send_reservations.store(next, Ordering::Relaxed);
        Some(NifSendReservation {
            producer: Arc::clone(self),
            active: true,
            trace_staged: AtomicBool::new(false),
        })
    }

    /// Stage a message already detached by a cross-thread transport envelope.
    ///
    /// Returns `false` when owner exit already closed admission.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn stage_detached_message_token(
        &self,
        term: dreamvm_term::OffHeapTerm,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        guard.push(StagedEntry::Message {
            term,
            token: StagedMsgToken::detach(token),
            priority,
        });
        self.staged_messages.fetch_add(1, Ordering::Release);
        // Published under the lock so a lock-free `take_staged` reader that
        // observes a non-zero count is guaranteed to see the entry once it
        // acquires the lock.
        self.staged_len.store(guard.len(), Ordering::Release);
        true
    }

    /// Stage one complete resident signal purpose while owner admission is open.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(dead_code)]
    pub(crate) fn stage_resident_signal_recipe(
        &self,
        recipe: ResidentSignalPublicationRecipe,
    ) -> bool {
        self.stage_detached_signal(StagedSignal::from_resident_recipe(recipe))
    }

    /// Commit one allocation-complete selected signal entry.
    ///
    /// Rejection returns ownership out of the staging lock before destruction.
    /// The caller may therefore pair this with a prepared wake without a lock
    /// re-entry or payload destructor running in the producer critical section.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn begin_prepared_resident_signal_commit(
        &self,
        prepared: PreparedResidentSignalBatch,
    ) -> Result<PreparedResidentSignalCommit<'_>, PreparedResidentSignalBatch> {
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            drop(guard);
            return Err(prepared);
        }
        let batch = match prepared.try_into_batch() {
            Ok(batch) => batch,
            Err(prepared) => {
                drop(guard);
                return Err(prepared);
            }
        };
        Ok(PreparedResidentSignalCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
        })
    }

    /// Admit one allocation-complete system-task reply with its paired wake.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn begin_prepared_system_task_reply_commit(
        &self,
        prepared: PreparedResidentSystemTaskReplyBatch,
    ) -> Option<PreparedResidentSystemTaskReplyCommit<'_>> {
        let batch = match prepared.try_into_batch() {
            Ok(batch) => batch,
            Err(prepared) => {
                drop(prepared);
                return None;
            }
        };
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            drop(guard);
            drop(batch);
            return None;
        }
        Some(PreparedResidentSystemTaskReplyCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
        })
    }

    /// Admit one allocation-complete exit trace with its paired wake.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn begin_prepared_exit_trace_commit(
        &self,
        prepared: PreparedResidentExitTraceBatch,
    ) -> Option<PreparedResidentSystemTaskReplyCommit<'_>> {
        let batch = match prepared.try_into_batch() {
            Ok(batch) => batch,
            Err(prepared) => {
                drop(prepared);
                return None;
            }
        };
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            drop(guard);
            drop(batch);
            return None;
        }
        Some(PreparedResidentSystemTaskReplyCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
        })
    }

    /// Stage a signal for the owning process. High-priority routing (a direct
    /// kill preempting) is applied by [`Inbox::ingest`] via [`Inbox::push_signal`]
    /// at fold time, so it is identical to a directly-pushed signal.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_signal(&self, signal: Signal) {
        let _ = self.try_stage_signal(signal);
    }

    /// Stage a signal only while owner admission remains open.
    ///
    /// Delivery routes use the result to preserve one accepted stage to one
    /// exact wake. Callers that intentionally treat closure as a silent drop may
    /// continue to use [`Self::stage_signal`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn try_stage_signal(&self, signal: Signal) -> bool {
        self.stage_detached_signal(StagedSignal::detach(signal))
    }

    /// Stage a relationship operation only while the owner can account for it.
    ///
    /// This shares the staging lock with [`Self::close_and_take_staged`]. If
    /// admission wins, normal signal handling or exit cleanup owns the operation.
    /// If closure wins, the caller observes `false` and completes the operation's
    /// dead-target path.
    pub(crate) fn stage_relationship_signal(&self, signal: Signal) -> bool {
        debug_assert!(matches!(
            &signal,
            Signal::Link { .. }
                | Signal::Unlink { .. }
                | Signal::UnlinkAck { .. }
                | Signal::Monitor { .. }
                | Signal::Demonitor { .. }
        ));
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let signal = StagedSignal::detach(signal);
        #[cfg(feature = "term-heap-kernel-migration")]
        let signal = StagedSignal::from_identity_signal(signal);
        guard.push(StagedEntry::Signal(Box::new(signal)));
        self.staged_signals.fetch_add(1, Ordering::Release);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.staged_len.store(guard.len(), Ordering::Release);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.staged_len.fetch_add(1, Ordering::Release);
        true
    }

    /// Stage a signal already converted to its detached transfer form.
    ///
    /// Returns whether the owner admitted the signal. Most delivery signals
    /// may treat rejection as the ordinary dead-target drop. System-task
    /// callers must observe `false` so they can send the required failure
    /// reply instead of silently losing the request after a stale directory
    /// lookup races process closure.
    pub(crate) fn stage_detached_signal(&self, signal: StagedSignal) -> bool {
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        guard.push(StagedEntry::Signal(Box::new(signal)));
        self.staged_signals.fetch_add(1, Ordering::Release);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.staged_len.store(guard.len(), Ordering::Release);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.staged_len.fetch_add(1, Ordering::Release);
        true
    }

    /// Take the whole staged buffer (FIFO), leaving it empty. Consumer-side,
    /// called by [`Inbox::ingest`]. The lock is held only for the `mem::take`;
    /// routing then runs lock-free on the returned `Vec` -- the single-lock shape
    /// the loom-proven prototype (`dreamvm_resources::decoupled_inbox`) models.
    ///
    /// For an initialized producer whose buffer is empty, the fast path reads
    /// `staged_len` with Acquire ordering and returns an empty, unallocated
    /// `Vec` without taking the producer mutex. At `+S 1`, the producer slot
    /// remains uninitialized, so [`Inbox::take_staged`] bypasses this method. A
    /// stager publishes the count under the mutex (Release) after pushing, so a
    /// reader that sees a non-zero count and then locks is guaranteed to observe
    /// the staged entry.
    fn take_staged(&self) -> Vec<StagedEntry> {
        if self.staged_len.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.staged_len.store(0, Ordering::Release);
        self.staged_messages.store(0, Ordering::Release);
        self.staged_signals.store(0, Ordering::Release);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let staged = std::mem::take(&mut *guard);
        #[cfg(feature = "term-heap-kernel-migration")]
        let staged = guard.drain().collect();
        staged
    }

    /// Fence and take one selected owner-side staged batch.
    ///
    /// The returned guard retains the producer mutex through destination
    /// publication. This is intentionally narrower than a generic dequeue:
    /// only the scheduler owner may combine it with a complete resident root
    /// transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn begin_guarded_resident_drain(&self) -> GuardedResidentStagedDrain<'_> {
        let mut staged = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let remaining_messages = self.staged_messages.swap(0, Ordering::Release);
        let remaining_signals = self.staged_signals.swap(0, Ordering::Release);
        self.staged_len.store(0, Ordering::Release);
        let drain = staged.drain();
        GuardedResidentStagedDrain {
            producer: self,
            staged,
            drain: Some(drain),
            remaining_messages,
            remaining_signals,
        }
    }

    /// Close new relationship and NIF-send admission.
    ///
    /// Any NIF send that reserved first is allowed to publish. Waiting uses a
    /// condition variable that releases `staged`, so trace routing back to this
    /// same inbox cannot deadlock.
    pub(crate) fn close_admission(&self) {
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let mut guard = guard;
            while self.nif_send_reservations.load(Ordering::Relaxed) != 0 {
                guard = self
                    .nif_send_reservations_drained
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        drop(guard);
    }

    /// Close admission and take every entry admitted first.
    pub(crate) fn close_and_take_staged(&self) -> Vec<StagedEntry> {
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        while self.nif_send_reservations.load(Ordering::Relaxed) != 0 {
            guard = self
                .nif_send_reservations_drained
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        self.staged_len.store(0, Ordering::Release);
        self.staged_messages.store(0, Ordering::Release);
        self.staged_signals.store(0, Ordering::Release);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let staged = std::mem::take(&mut *guard);
        #[cfg(feature = "term-heap-kernel-migration")]
        let staged = guard.drain().collect();
        staged
    }

    /// Number of messages admitted to the process but not folded into its
    /// scheduler-owned inbox yet.
    fn message_len(&self) -> usize {
        self.staged_messages.load(Ordering::Acquire)
    }

    /// Number of signals admitted to the process but not folded into its
    /// scheduler-owned inbox yet.
    fn signal_len(&self) -> usize {
        self.staged_signals.load(Ordering::Acquire)
    }
}

/// An admitted cross-scheduler NIF send whose trace must precede publication.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) struct NifSendReservation {
    producer: Arc<InboxProducer>,
    active: bool,
    trace_staged: AtomicBool,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl NifSendReservation {
    /// Stage this admitted send's process-trace event before its payload.
    ///
    /// This is the reservation-specific closure bypass: target exit may close
    /// generic producer admission after this send won its reservation, but it
    /// waits for that reservation to publish both entries. No unrelated stale
    /// producer can use this door.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn stage_trace(&self, term: &Term) {
        debug_assert!(self.active);
        assert!(
            !self.trace_staged.swap(true, Ordering::Relaxed),
            "one NIF-send reservation cannot publish two trace entries"
        );
        let term = dreamvm_term::OffHeapTerm::detach(term);
        let producer = &self.producer;
        let mut guard = producer
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(StagedEntry::Message {
            term,
            token: StagedMsgToken::detach(MsgToken::Undefined),
            priority: false,
        });
        producer.staged_messages.fetch_add(1, Ordering::Release);
        producer.staged_len.store(guard.len(), Ordering::Release);
    }

    /// Publish the payload after its ordinary send trace has been emitted.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn commit(mut self, term: &Term, token: MsgToken, priority: bool) {
        // Detach before taking the shared staging lock. If allocation unwinds,
        // this reservation's Drop can still release admission without a
        // poisoned mutex or an exit thread stranded on the condition variable.
        let term = dreamvm_term::OffHeapTerm::detach(term);
        let token = StagedMsgToken::detach(token);
        let producer = Arc::clone(&self.producer);
        let mut guard = producer
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(StagedEntry::Message {
            term,
            token,
            priority,
        });
        producer.staged_messages.fetch_add(1, Ordering::Release);
        producer.staged_len.store(guard.len(), Ordering::Release);
        Self::finish(&producer, &mut self.active);
    }

    fn finish(producer: &InboxProducer, active: &mut bool) {
        debug_assert!(*active);
        *active = false;
        let previous = producer
            .nif_send_reservations
            .fetch_sub(1, Ordering::Relaxed);
        debug_assert!(previous > 0);
        if previous == 1 {
            producer.nif_send_reservations_drained.notify_all();
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Drop for NifSendReservation {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let producer = Arc::clone(&self.producer);
        let _guard = producer
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::finish(&producer, &mut self.active);
    }
}

// ---------------------------------------------------------------------------
// Inbox
// ---------------------------------------------------------------------------

/// The unified per-process inbound queue: arrival-ordered messages + signals,
/// plus the separate high-priority kill queue.
///
/// The message-facing API (`push_message`, `try_receive`, `peek_current`,
/// `advance_save`, `consume_current`, `reset_save`, `peek_all`, `sweep`, ...)
/// presents the same selective-receive semantics the prior `Mailbox` did, but
/// over the MESSAGE entries of the unified deque -- signal entries are skipped
/// by the scan. The signal-facing API (`push_signal`, `next_signal`,
/// `pending_fatal_exit`, ...) presents the prior `SignalQueue` behaviour.
pub struct Inbox {
    /// Safe owner identity and exclusive nonwrapping publication epoch.
    #[cfg(feature = "term-heap-kernel-migration")]
    publication_identity: InboxPublicationIdentity,
    /// Messages and non-high-priority signals in true arrival order.
    entries: VecDeque<InboxEntry>,
    /// Selected EEP-76 priority-message lane. It is scanned before `entries`
    /// and preserves FIFO within the priority class without positional deque
    /// insertion after the heap commit.
    #[cfg(feature = "term-heap-kernel-migration")]
    priority_messages: VecDeque<InboxEntry>,
    /// High-priority signals (direct kill). Drained before `entries`; NOT part
    /// of the arrival-ordered deque (kill legitimately preempts).
    high_prio: VecDeque<Signal>,
    /// Selective-receive save pointer: a physical index into `entries` at which
    /// the next message scan begins.
    ///
    /// At a receive boundary the drain has already removed every signal entry
    /// (drain-before-scan), so `entries` is a pure message queue there and this
    /// index addresses messages directly -- identical to the prior
    /// `Mailbox::save_ptr`. The scan helpers nonetheless skip any signal entry
    /// defensively, so the pointer stays correct even when a signal is present
    /// (e.g. a native process inspecting its inbox before draining).
    ///
    /// Invariant: `save_ptr <= entries.len()`.
    save_ptr: usize,
    /// Length of the *priority-message prefix* (EEP-76). The first `prio_count`
    /// entries of `entries` are priority messages (delivered via
    /// `erlang:send(PrioAlias, Msg, [priority])`), held ahead of every ordinary
    /// message in strict FIFO-within-the-priority-class order. A new priority
    /// message inserts at physical index `prio_count`; ordinary messages and
    /// signals still append at the tail, so the prefix is always contiguous at
    /// the front and contains only messages (signals append behind it).
    ///
    /// WHY a positional prefix rather than a per-entry tag: priority messages are
    /// rare by design (the OTP reference manual warns against volume), and this
    /// keeps the message-dominated hot path's per-element footprint unchanged --
    /// when `prio_count == 0` (the overwhelming common case) every method behaves
    /// exactly as the pre-EEP-76 inbox and pays zero extra cost. It also matches
    /// OTP `erl_proc_sig_queue.c`: a priority message is inserted "after the last
    /// accepted priority message in the [message] queue" (`insert_prio_msg`),
    /// while ordinary messages go "at the end of the message queue".
    ///
    /// Maintenance: a priority insert bumps it; removing any entry at a physical
    /// index below the prefix boundary (a receive consuming a priority message, a
    /// flush, a sweep) shrinks it by one. Signal drains never touch it (signals
    /// live at index `>= prio_count`).
    ///
    /// Invariant: `prio_count <= message_len()` and every entry in
    /// `entries[..prio_count]` is an `InboxEntry::Message`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    prio_count: usize,
    /// Selected scan cursor for the independent priority-message lane.
    #[cfg(feature = "term-heap-kernel-migration")]
    priority_save_ptr: usize,
    /// Packed count of [`InboxEntry::Message`] entries and the exact number of
    /// in-place term slots [`Self::visit_roots_mut`] will expose from on-heap
    /// messages and their live sequence-trace labels.
    ///
    /// Packing both values into the former message-count word keeps the hot
    /// process layout unchanged. The collector uses the O(1) root half to
    /// reserve a large default on-heap mailbox in one allocation. Residency is
    /// counted per message, so a large off-heap mailbox does not cause an
    /// equally large empty reservation.
    message_counts: InboxMessageCounts,
    /// Cached count of pending signals across BOTH the high-priority queue and
    /// the `InboxEntry::Signal` entries in `entries`. Mirrors the packed
    /// message count
    /// so `signal_len` / `signal_is_empty` -- polled every scheduler slot --
    /// stay O(1) instead of scanning the whole deque. Every signal
    /// enqueue/dequeue updates it; a debug reconciliation against the O(n) scan
    /// (`scan_signal_len`) guards against a missed update.
    signal_count: usize,
    /// Signal scan floor: `entries[..signal_floor]` contains NO
    /// [`InboxEntry::Signal`] -- a monotone lower bound the signal scanners
    /// start from instead of index 0.
    ///
    /// WHY: in the OTP signal-queue model every incoming message is a SIGNAL
    /// until the owner converts it in place, so under sustained delivery the
    /// deque is a long converted-message prefix followed by fresh signals at
    /// the tail. Scanning from 0 per take made `take_next_queued_signal` the
    /// single hottest symbol of the cross-scheduler stress rig (14.1%,
    /// `mscheduler_stress.escript`, frame-pointer perf 2026-07-02). The floor
    /// marches past the prefix: each conversion advances it one slot, so the
    /// steady-state scan is O(1).
    ///
    /// Maintenance: signal pushes APPEND (tail), so they never invalidate the
    /// bound; message removals below the floor shift it down by one (the same
    /// adjustment `save_ptr` makes); the signal scanners reset it to the index
    /// they removed from; the in-place conversion advances it past the message
    /// it inserted. A debug reconciliation (`debug_assert_signal_floor`) runs
    /// in every scanner, mirroring the `signal_count` oracle.
    signal_floor: usize,
    /// Monotone count of entries removed via [`Inbox::remove_entry`].
    ///
    /// A native selective-receive (`NativeOutcome::AwaitMailbox`) holds a
    /// physical-index WATERMARK on its await state (outside this inbox, so the
    /// `remove_entry` save-pointer shift-adjust never reaches it). A removal
    /// below that watermark would shift the entry it addresses, so the await
    /// snapshots this counter and forces a conservative full re-scan whenever it
    /// moved. Bumped in `remove_entry` -- the sole removal path a live await sees
    /// (its own `take_matching` removal and the exit-interrupt poll-once both
    /// route through it; a process's own bytecode `receive` cannot run while it
    /// is parked on an await, so the direct message-consume paths never race a
    /// live watermark).
    removals: u64,
    /// The thread-safe outer staging buffer: any sender on any scheduler stages
    /// into this; the owning scheduler folds it into `entries` via
    /// [`Inbox::ingest`] before each scan. STABLE across migration once created,
    /// and created lazily because `+S 1` never publishes producer
    /// handles into the cross-scheduler inbox directory. If process closure
    /// wins before publication, the slot instead holds the shared inert closed
    /// producer so a later publication attempt cannot reopen admission.
    producer: OnceLock<Arc<InboxProducer>>,
}

impl Inbox {
    /// Construct an empty inbox.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "term-heap-kernel-migration")]
            publication_identity: InboxPublicationIdentity::new(),
            entries: VecDeque::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            priority_messages: VecDeque::new(),
            high_prio: VecDeque::new(),
            save_ptr: 0,
            #[cfg(feature = "term-heap-kernel-migration")]
            priority_save_ptr: 0,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            prio_count: 0,
            message_counts: InboxMessageCounts::default(),
            signal_count: 0,
            signal_floor: 0,
            removals: 0,
            producer: OnceLock::new(),
        }
    }

    /// Return the private resident entry's layout without exposing its word
    /// fields or message variant.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub const fn resident_entry_layout() -> (usize, usize) {
        (
            std::mem::size_of::<InboxEntry>(),
            std::mem::align_of::<InboxEntry>(),
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn publication_snapshot(&self) -> InboxPublicationSnapshot {
        InboxPublicationSnapshot {
            entries_len: self.entries.len(),
            entries_capacity: self.entries.capacity(),
            priority_messages_len: self.priority_messages.len(),
            priority_messages_capacity: self.priority_messages.capacity(),
            high_prio_len: self.high_prio.len(),
            high_prio_capacity: self.high_prio.capacity(),
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            message_counts: self.message_counts.0,
            signal_count: self.signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        }
    }

    /// Reserve the exact deque slot and packed counter transition for one
    /// unpublished resident message.
    ///
    /// The returned credit owns no inbox borrow. The scheduler may therefore
    /// enumerate the complete process roots and run the destination heap
    /// install before consuming the credit in
    /// [`Self::publish_resident_message`].
    ///
    /// # Errors
    ///
    /// Returns an allocation rejection or a typed packed-counter overflow
    /// before the candidate or any detached source is consumed.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn reserve_message_insertion(
        &mut self,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        let expected_roots = 1 + usize::from(matches!(token, InboxMessageTokenPurpose::Install(_)));
        if root_count != expected_roots {
            return Err(InboxMessageInsertionReservationRejection::RootArity);
        }
        let Some(after) = self.message_counts.checked_add(1, root_count) else {
            return Err(InboxMessageInsertionReservationRejection::CounterOverflow);
        };
        let reservation = self
            .publication_identity
            .reserve()
            .map_err(InboxMessageInsertionReservationRejection::Reservation)?;
        let destination = if priority {
            &mut self.priority_messages
        } else {
            &mut self.entries
        };
        destination
            .try_reserve(1)
            .map_err(InboxMessageInsertionReservationRejection::Allocation)?;
        let snapshot = self.publication_snapshot();
        let final_state = snapshot
            .after_message(priority, after.0)
            .ok_or(InboxMessageInsertionReservationRejection::CounterOverflow)?;
        Ok(InboxMessageInsertionReservation {
            credit: ResidentInboxPublicationCredit {
                reservation: reservation.seal(snapshot),
                after_counts: after.0,
                final_state,
            },
            token,
            priority,
            root_count,
        })
    }

    /// Cancel one still-current scheduler-built mailbox reservation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn cancel_message_insertion(
        &mut self,
        reservation: InboxMessageInsertionReservation,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        reservation.credit.reservation.validate(
            self,
            reservation.credit.final_state,
            reservation
                .credit
                .reservation
                .rollback
                .and_then(|rollback| {
                    rollback
                        .snapshot
                        .after_message(reservation.priority, reservation.credit.after_counts)
                }),
        )?;
        drop(reservation);
        Ok(())
    }

    /// Publish already installed scheduler message roots without allocation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn publish_reserved_messages(
        &mut self,
        reservation: InboxMessageInsertionReservation,
        roots: Box<[ExecutionWord]>,
        _unused: Option<()>,
    ) {
        assert_eq!(roots.len(), reservation.root_count);
        reservation
            .credit
            .reservation
            .validate(
                self,
                reservation.credit.final_state,
                reservation
                    .credit
                    .reservation
                    .rollback
                    .and_then(|rollback| {
                        rollback
                            .snapshot
                            .after_message(reservation.priority, reservation.credit.after_counts)
                    }),
            )
            .expect("an exclusive destination retains its mailbox reservation");
        let term = roots[0];
        let token = match reservation.token {
            InboxMessageTokenPurpose::Preserve => ResidentInboxMsgToken::Undefined,
            InboxMessageTokenPurpose::Reset => ResidentInboxMsgToken::Nil,
            InboxMessageTokenPurpose::Install(metadata) => {
                ResidentInboxMsgToken::Token(metadata.into_resident(roots[1]))
            }
        };
        let entry = InboxEntry::Message { term, token };
        if reservation.priority {
            self.priority_messages.push_back(entry);
        } else {
            self.entries.push_back(entry);
        }
        let final_state = reservation.credit.final_state;
        reservation.credit.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn prepare_resident_message_publication(
        &mut self,
        placeholder: ExecutionWord,
        message: ResidentStagedMessage,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        let roots = message.root_count();
        let Some(after) = self.message_counts.checked_add(1, roots) else {
            return Err(ResidentInboxPublicationPreparationError::CounterOverflow { message });
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(rejection) => {
                return Err(ResidentInboxPublicationPreparationError::Reservation {
                    rejection,
                    message,
                });
            }
        };
        let destination = if message.priority {
            &mut self.priority_messages
        } else {
            &mut self.entries
        };
        if let Err(error) = destination.try_reserve(1) {
            return Err(ResidentInboxPublicationPreparationError::Allocation { error, message });
        }
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_message(message.priority, after.0) else {
            return Err(ResidentInboxPublicationPreparationError::CounterOverflow { message });
        };
        let reservation = reservation.seal(snapshot);
        let ResidentStagedMessage {
            cohort,
            token,
            priority,
        } = message;
        let token = match token {
            ResidentStagedSeqTrace::Preserve => ResidentInboxMsgToken::Undefined,
            ResidentStagedSeqTrace::Reset => ResidentInboxMsgToken::Nil,
            ResidentStagedSeqTrace::Live(metadata) => {
                ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                    label: placeholder,
                    metadata,
                })
            }
        };
        Ok(PreparedResidentInboxPublication {
            credit: ResidentInboxPublicationCredit {
                reservation,
                after_counts: after.0,
                final_state,
            },
            cohort,
            payload: placeholder,
            token,
            priority,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_resident_system_task_reply_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSystemTaskReplyRecipe,
    ) -> Result<
        PrevalidatedResidentSystemTaskReplyPublication,
        ResidentSystemTaskReplyPublicationPreparationFailure,
    > {
        let output = placeholder;
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (request_id, plan, tag, result) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentSystemTaskReplyPlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentSystemTaskReplyPublication {
            reservation,
            request_id: Some(request_id),
            plan: Some(plan),
            tag,
            result,
            output,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_resident_exit_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentExitTraceRecipe,
    ) -> Result<
        PrevalidatedResidentExitTracePublication,
        ResidentExitTracePublicationPreparationFailure,
    > {
        let output = placeholder;
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentExitTracePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentExitTracePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (reason, plan, tracee, timestamp) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(ResidentExitTracePlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentExitTracePublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentExitTracePlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentExitTracePublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentExitTracePublication {
            reservation,
            reason: Some(reason),
            plan: Some(plan),
            tracee,
            timestamp,
            output,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Reserve the exact signal-lane slot and counter transition for one
    /// resident signal, including a zero-root scalar signal.
    ///
    /// The returned candidate owns inert role slots and the complete detached
    /// recipe without exposing either. Scheduler integration must prepare its
    /// existing owned-term cohort installer under the complete RootInventory
    /// before this process layer can add an install and publish terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn prepare_resident_signal_publication(
        &mut self,
        _placeholder: ExecutionWord,
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalPublication, ResidentSignalPublicationPreparationError> {
        let Some(after_signal_count) = self.signal_count.checked_add(1) else {
            return Err(ResidentSignalPublicationPreparationError::CounterOverflow { recipe });
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(rejection) => {
                return Err(ResidentSignalPublicationPreparationError::Reservation {
                    rejection,
                    recipe,
                });
            }
        };
        let lane = if recipe.is_high_priority() {
            if let Err(error) = self.high_prio.try_reserve(1) {
                return Err(ResidentSignalPublicationPreparationError::Allocation {
                    error,
                    recipe,
                });
            }
            ResidentSignalPublicationLane::HighPriority
        } else {
            if let Err(error) = self.entries.try_reserve(1) {
                return Err(ResidentSignalPublicationPreparationError::Allocation {
                    error,
                    recipe,
                });
            }
            ResidentSignalPublicationLane::Normal
        };
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(lane, after_signal_count) else {
            return Err(ResidentSignalPublicationPreparationError::CounterOverflow { recipe });
        };
        let reservation = reservation.seal(snapshot);
        recipe.retain_scalar_contract();
        let (roots, target) = recipe.into_prepared_signal();
        Ok(PreparedResidentSignalPublication {
            credit: ResidentSignalPublicationCredit {
                reservation,
                lane,
                after_signal_count,
                final_state,
            },
            roots,
            target,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_resident_identity_signal_publication_from_signal(
        &mut self,
        signal: Signal,
    ) -> Result<PreparedResidentSignalPublication, ResidentIdentitySignalPublicationPreparationError>
    {
        let Some(after_signal_count) = self.signal_count.checked_add(1) else {
            return Err(
                ResidentIdentitySignalPublicationPreparationError::CounterOverflow { signal },
            );
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(rejection) => {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::Reservation {
                        rejection,
                        signal,
                    },
                );
            }
        };
        let lane = if is_high_priority(&signal) {
            if self.high_prio.try_reserve(1).is_err() {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::Allocation { signal },
                );
            }
            ResidentSignalPublicationLane::HighPriority
        } else {
            if self.entries.try_reserve(1).is_err() {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::Allocation { signal },
                );
            }
            ResidentSignalPublicationLane::Normal
        };
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(lane, after_signal_count) else {
            return Err(
                ResidentIdentitySignalPublicationPreparationError::CounterOverflow { signal },
            );
        };
        Ok(PreparedResidentSignalPublication {
            credit: ResidentSignalPublicationCredit {
                reservation: reservation.seal(snapshot),
                lane,
                after_signal_count,
                final_state,
            },
            roots: None,
            target: PreparedSignalTarget::Zero {
                storage: PreparedSignalTarget::storage(),
                signal,
            },
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_staged_publication(
        &mut self,
        placeholder: ExecutionWord,
        entry: StagedEntry,
    ) -> Result<PrevalidatedResidentStagedPublication, ResidentStagedPublicationPreparationFailure>
    {
        match entry {
            StagedEntry::ResidentMessage(message) => {
                let prepared = match self.prepare_resident_message_publication(placeholder, message)
                {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentMessage(error.into_message()),
                        ));
                    }
                };
                if self
                    .validate_resident_message_publication(&prepared)
                    .is_err()
                {
                    return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                        StagedEntry::ResidentMessage(restore_prepared_message(prepared)),
                    ));
                }
                Ok(PrevalidatedResidentStagedPublication::Message(
                    self.prevalidate_resident_message_publication(prepared)
                        .expect("the unchanged prepared message remains validated"),
                ))
            }
            StagedEntry::ResidentSystemTaskReply(recipe) => self
                .prepare_resident_system_task_reply_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SystemTaskReply)
                .map_err(|failure| match failure {
                    ResidentSystemTaskReplyPublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSystemTaskReply(recipe),
                        )
                    }
                    ResidentSystemTaskReplyPublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSystemTaskReply(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentExitTrace(recipe) => self
                .prepare_resident_exit_trace_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::ExitTrace)
                .map_err(|failure| match failure {
                    ResidentExitTracePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentExitTrace(recipe),
                        )
                    }
                    ResidentExitTracePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentExitTrace(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let ResidentStagedSignal::Recipe(recipe) = signal.into_resident_signal() else {
                    unreachable!("a selected system-task request retains one rooted recipe")
                };
                let prepared = match self.prepare_resident_signal_publication(placeholder, recipe) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSystemTaskRequest {
                                signal: Box::new(StagedSignal::from_resident_recipe(
                                    error.into_recipe(),
                                )),
                                failure,
                            },
                        ));
                    }
                };
                if self
                    .validate_resident_signal_publication(&prepared)
                    .is_err()
                {
                    return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                        StagedEntry::ResidentSystemTaskRequest {
                            signal: Box::new(StagedSignal::from_resident_recipe(
                                restore_prepared_signal(prepared),
                            )),
                            failure,
                        },
                    ));
                }
                let publication = self
                    .prevalidate_resident_signal_publication(prepared)
                    .expect("the unchanged system-task request remains validated");
                Ok(PrevalidatedResidentStagedPublication::SystemTaskRequest {
                    publication,
                    failure,
                })
            }
            StagedEntry::Signal(signal) => {
                let (prepared, identity) = match signal.into_resident_signal() {
                    ResidentStagedSignal::Recipe(recipe) => {
                        match self.prepare_resident_signal_publication(placeholder, recipe) {
                            Ok(prepared) => (prepared, false),
                            Err(error) => {
                                return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                                    StagedEntry::Signal(Box::new(
                                        StagedSignal::from_resident_recipe(error.into_recipe()),
                                    )),
                                ));
                            }
                        }
                    }
                    ResidentStagedSignal::Identity(signal) => {
                        match self.prepare_resident_identity_signal_publication_from_signal(signal)
                        {
                            Ok(prepared) => (prepared, true),
                            Err(error) => {
                                let (_, signal) = error.into_parts();
                                return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                                    StagedEntry::Signal(Box::new(
                                        StagedSignal::from_identity_signal(signal),
                                    )),
                                ));
                            }
                        }
                    }
                };
                if self
                    .validate_resident_signal_publication(&prepared)
                    .is_err()
                {
                    let entry = if identity {
                        let PreparedResidentSignalPublication {
                            credit,
                            roots,
                            target,
                            _thread_bound: _,
                        } = prepared;
                        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(
                            restore_identity_signal(credit, roots, target),
                        )))
                    } else {
                        StagedEntry::Signal(Box::new(StagedSignal::from_resident_recipe(
                            restore_prepared_signal(prepared),
                        )))
                    };
                    return Err(ResidentStagedPublicationPreparationFailure::Fatal(entry));
                }
                let publication = self
                    .prevalidate_resident_signal_publication(prepared)
                    .expect("the unchanged prepared signal remains validated");
                Ok(if identity {
                    PrevalidatedResidentStagedPublication::Identity(publication)
                } else {
                    PrevalidatedResidentStagedPublication::Signal(publication)
                })
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            StagedEntry::Message { .. } => unreachable!(),
        }
    }
}

impl Inbox {
    /// Validate one message credit before any root or source enters transit.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn validate_resident_message_publication(
        &self,
        publication: &PreparedResidentInboxPublication,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        publication.credit.reservation.validate(
            self,
            publication.credit.final_state,
            publication
                .credit
                .reservation
                .rollback
                .and_then(|rollback| {
                    rollback
                        .snapshot
                        .after_message(publication.priority, publication.credit.after_counts)
                }),
        )
    }

    /// Validate one message credit before any root or source enters transit.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn prevalidate_resident_message_publication(
        &self,
        publication: PreparedResidentInboxPublication,
    ) -> Result<PrevalidatedResidentInboxPublication, ResidentInboxPublicationCreditRejection> {
        self.validate_resident_message_publication(&publication)?;
        let PreparedResidentInboxPublication {
            credit,
            cohort,
            payload,
            token,
            priority,
            _thread_bound: _,
        } = publication;
        Ok(PrevalidatedResidentInboxPublication {
            credit,
            cohort,
            payload,
            token,
            priority,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Validate one signal credit before any root or source enters transit.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn validate_resident_signal_credit(
        &self,
        credit: &ResidentSignalPublicationCredit,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        credit.reservation.validate(
            self,
            credit.final_state,
            credit.reservation.rollback.and_then(|rollback| {
                rollback
                    .snapshot
                    .after_signal(credit.lane, credit.after_signal_count)
            }),
        )
    }

    /// Validate one signal credit before any root or source enters transit.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn validate_resident_signal_publication(
        &self,
        publication: &PreparedResidentSignalPublication,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        self.validate_resident_signal_credit(&publication.credit)
    }

    /// Validate one signal credit before any root or source enters transit.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn prevalidate_resident_signal_publication(
        &self,
        publication: PreparedResidentSignalPublication,
    ) -> Result<PrevalidatedResidentSignalPublication, ResidentInboxPublicationCreditRejection>
    {
        self.validate_resident_signal_publication(&publication)?;
        let PreparedResidentSignalPublication {
            credit,
            roots,
            target,
            _thread_bound: _,
        } = publication;
        Ok(PrevalidatedResidentSignalPublication {
            credit,
            roots,
            target,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Bind one installed carrier to the exact inbox that owns its reservation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn prepare_scheduler_resident_inbox_postcommit(
        &mut self,
        publication: SchedulerResidentInboxPostcommitPublication,
    ) -> PreparedSchedulerResidentInboxPostcommitPublication<'_> {
        PreparedSchedulerResidentInboxPostcommitPublication {
            inbox: self,
            publication,
        }
    }

    /// Consume the owner-qualified postcommit token into exact queue state.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_scheduler_resident_inbox_postcommit(
        &mut self,
        publication: SchedulerResidentInboxPostcommitPublication,
    ) -> bool {
        let SchedulerResidentInboxPostcommitPublication {
            kind,
            retirement_incident,
            _thread_bound: _,
        } = publication;
        let final_state = match kind {
            SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry,
                priority,
            } => {
                if priority {
                    self.priority_messages.push_back(entry);
                } else {
                    self.entries.push_back(entry);
                }
                let final_state = credit.final_state;
                credit.reservation.finish();
                final_state
            }
            SchedulerResidentInboxPostcommitKind::Signal { credit, signal } => {
                match credit.lane {
                    ResidentSignalPublicationLane::Normal => {
                        self.entries.push_back(InboxEntry::Signal(signal));
                    }
                    ResidentSignalPublicationLane::HighPriority => {
                        self.high_prio.push_back(*signal);
                    }
                }
                let final_state = credit.final_state;
                credit.reservation.finish();
                final_state
            }
        };
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
        retirement_incident
    }

    // -- producer / ingest (cross-scheduler delivery, ADR 0022) -------------

    /// A cloneable handle to this inbox's thread-safe producer end. A sender on
    /// any scheduler stages messages/signals through it WITHOUT `&mut` on the
    /// owning scheduler; the handle stays valid across migration (the `Arc`
    /// moves with the process). The sharded `pid -> Arc<InboxProducer>`
    /// addressing directory (a later sub-chunk) hands these out at spawn.
    pub fn producer(&self) -> Arc<InboxProducer> {
        Arc::clone(self.producer.get_or_init(|| InboxProducer::new(false)))
    }

    /// Take this inbox's staged cross-scheduler entries (FIFO), leaving the
    /// producer empty. The owning scheduler uses this when it must ROUTE each
    /// staged entry rather than blindly fold it -- specifically so a staged
    /// `{io_reply, Ref, Reply}` message can hit the `io_reply_waiters` trap-slot
    /// intercept (which needs `&mut` table state, above this layer) instead of
    /// landing in the mailbox. [`Inbox::ingest`] is the blind-fold counterpart for
    /// callers with no intercept concern (the inbox unit tests). An
    /// uninitialized producer slot, including at `+S 1`, returns an empty
    /// `Vec` without calling `InboxProducer::take_staged`. Once initialized, an
    /// empty producer performs one Acquire load and avoids its mutex.
    pub fn take_staged(&self) -> Vec<StagedEntry> {
        self.producer
            .get()
            .map_or_else(Vec::new, |producer| producer.take_staged())
    }

    /// Close cross-scheduler admission without consuming staged work.
    pub(crate) fn close_admission(&self) {
        self.producer
            .get_or_init(InboxProducer::permanently_closed)
            .close_admission();
    }

    /// Close cross-scheduler relationship admission and take prior work.
    pub(crate) fn close_and_take_staged(&self) -> Vec<StagedEntry> {
        self.producer
            .get_or_init(InboxProducer::permanently_closed)
            .close_and_take_staged()
    }

    /// Preallocate and copy the rootless relationship suffix visible to exit.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_relationships(
        &self,
    ) -> Result<Vec<SelectedQueuedExitRelationship>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .filter(|signal| SelectedQueuedExitRelationship::from_signal(signal).is_some())
            .count();
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(count)?;
        prepared.extend(
            self.signal_iter()
                .filter_map(SelectedQueuedExitRelationship::from_signal),
        );
        Ok(prepared)
    }

    /// Preallocate and copy queued system-task metadata visible to exit.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_system_tasks(
        &self,
    ) -> Result<Vec<SelectedQueuedExitSystemTask>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .filter(|signal| SelectedQueuedExitSystemTask::from_signal(signal).is_some())
            .count();
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(count)?;
        prepared.extend(
            self.signal_iter()
                .filter_map(SelectedQueuedExitSystemTask::from_signal),
        );
        Ok(prepared)
    }

    /// Preserve the mixed queued request order across typed exit carriers.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_reply_order(
        &self,
    ) -> Result<Vec<SelectedQueuedExitReplyOrder>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .filter(|signal| {
                matches!(
                    signal,
                    Signal::SystemTask { .. }
                        | Signal::IsProcessAlive { .. }
                        | Signal::InternalSystemTask { .. }
                )
            })
            .count();
        let mut order = Vec::new();
        order.try_reserve_exact(count)?;
        order.extend(self.signal_iter().filter_map(|signal| match signal {
            Signal::SystemTask { .. } => Some(SelectedQueuedExitReplyOrder::SystemTask),
            Signal::IsProcessAlive { .. } | Signal::InternalSystemTask { .. } => {
                Some(SelectedQueuedExitReplyOrder::ProcessLiveness)
            }
            _ => None,
        }));
        Ok(order)
    }

    /// Count queued ordered-liveness requests before owner exit mutates state.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_process_liveness_count(&self) -> usize {
        self.signal_iter()
            .filter(|signal| {
                matches!(
                    signal,
                    Signal::IsProcessAlive { .. } | Signal::InternalSystemTask { .. }
                )
            })
            .count()
    }

    /// Count queued ordered introspection requests before owner exit mutates
    /// state. Each request already retains one default-`undefined` caller reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_introspect_count(&self) -> usize {
        self.signal_iter()
            .filter(|signal| matches!(signal, Signal::IntrospectRequest { .. }))
            .count()
    }

    /// Remove the exact preflighted relationship suffix without allocating.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_relationships(
        &mut self,
        expected: &[SelectedQueuedExitRelationship],
    ) {
        let mut observed = 0usize;
        let mut index = 0usize;
        while index < self.entries.len() {
            let relationship = match &self.entries[index] {
                InboxEntry::Signal(signal) => SelectedQueuedExitRelationship::from_signal(signal),
                InboxEntry::Message { .. } => None,
            };
            let Some(relationship) = relationship else {
                index += 1;
                continue;
            };
            assert_eq!(
                expected.get(observed),
                Some(&relationship),
                "selected exit commits the exact preflighted relationship order"
            );
            let InboxEntry::Signal(_) = self.entries.remove(index).expect("index remains valid")
            else {
                unreachable!("relationship preflight selected one signal")
            };
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
            observed += 1;
        }
        assert_eq!(
            observed,
            expected.len(),
            "selected exit removes every preflighted relationship exactly once"
        );
        self.signal_floor = self
            .entries
            .iter()
            .position(|entry| matches!(entry, InboxEntry::Signal(_)))
            .unwrap_or(self.entries.len());
    }

    /// Remove the exact preflighted queued system tasks without allocating.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_system_tasks(
        &mut self,
        expected: &[SelectedQueuedExitSystemTask],
    ) {
        let mut observed = 0usize;
        let mut index = 0usize;
        while index < self.entries.len() {
            let task = match &self.entries[index] {
                InboxEntry::Signal(signal) => SelectedQueuedExitSystemTask::from_signal(signal),
                InboxEntry::Message { .. } => None,
            };
            let Some(task) = task else {
                index += 1;
                continue;
            };
            assert_eq!(
                expected.get(observed),
                Some(&task),
                "selected exit commits the exact queued system-task order"
            );
            let InboxEntry::Signal(_) = self.entries.remove(index).expect("index remains valid")
            else {
                unreachable!("system-task preflight selected one signal")
            };
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
            observed += 1;
        }
        assert_eq!(
            observed,
            expected.len(),
            "selected exit removes every queued system task exactly once"
        );
        self.signal_floor = self
            .entries
            .iter()
            .position(|entry| matches!(entry, InboxEntry::Signal(_)))
            .unwrap_or(self.entries.len());
    }

    /// Remove the exact preflighted liveness requests into prepared replies.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_process_liveness(
        &mut self,
        expected: usize,
        replies: &mut Vec<crate::PreparedResidentSignalDelivery>,
    ) {
        let initial = replies.len();
        assert!(
            replies.capacity().saturating_sub(initial) >= expected,
            "selected exit preallocates the exact liveness reply capacity"
        );
        let mut index = 0usize;
        while index < self.entries.len() {
            let is_request = matches!(
                &self.entries[index],
                InboxEntry::Signal(signal)
                    if matches!(
                        &**signal,
                        Signal::IsProcessAlive { .. } | Signal::InternalSystemTask { .. }
                    )
            );
            if !is_request {
                index += 1;
                continue;
            }
            let InboxEntry::Signal(signal) =
                self.entries.remove(index).expect("index remains valid")
            else {
                unreachable!("liveness preflight selected one signal")
            };
            let reply = match *signal {
                Signal::IsProcessAlive { reply } | Signal::InternalSystemTask { reply, .. } => {
                    reply
                }
                _ => unreachable!("boolean request preflight selected its exact request"),
            };
            replies.push(reply);
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
        }
        assert_eq!(
            replies.len() - initial,
            expected,
            "selected exit removes every preflighted liveness request exactly once"
        );
        self.signal_floor = self
            .entries
            .iter()
            .position(|entry| matches!(entry, InboxEntry::Signal(_)))
            .unwrap_or(self.entries.len());
    }

    /// Remove the exact preflighted introspection requests into their
    /// default-`undefined` stable caller replies.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_introspect(
        &mut self,
        expected: usize,
        retired: &mut Vec<RetiredSelectedIntrospectRequest>,
    ) {
        let initial = retired.len();
        assert!(
            retired.capacity().saturating_sub(initial) >= expected,
            "selected exit preallocates the exact introspection retirement capacity"
        );
        let mut index = 0usize;
        while index < self.entries.len() {
            let is_request = matches!(
                &self.entries[index],
                InboxEntry::Signal(signal)
                    if matches!(&**signal, Signal::IntrospectRequest { .. })
            );
            if !is_request {
                index += 1;
                continue;
            }
            let InboxEntry::Signal(signal) =
                self.entries.remove(index).expect("index remains valid")
            else {
                unreachable!("introspection preflight selected one signal")
            };
            let Signal::IntrospectRequest {
                items,
                reply,
                observe_self_as_running: _,
            } = *signal
            else {
                unreachable!("introspection preflight selected its exact request")
            };
            retired.push(RetiredSelectedIntrospectRequest::new(reply, items));
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
        }
        assert_eq!(
            retired.len() - initial,
            expected,
            "selected exit removes every preflighted introspection request exactly once"
        );
        self.signal_floor = self
            .entries
            .iter()
            .position(|entry| matches!(entry, InboxEntry::Signal(_)))
            .unwrap_or(self.entries.len());
    }

    /// Reserve exact exit-signal buffers and close ingress under one producer
    /// lock acquisition.
    ///
    /// No sender can publish between the capacity snapshot and the close. The
    /// caller may therefore fold the returned staged batch and fill both
    /// buffers without any later allocation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn prepare_exit_and_close(
        &mut self,
    ) -> Result<(Vec<StagedEntry>, PreparedExitSignals), PrepareExitError> {
        let Some(producer) = self.producer.get().map(Arc::clone) else {
            let mut relationships = Vec::new();
            relationships
                .try_reserve_exact(self.signal_count)
                .map_err(PrepareExitError::Allocation)?;
            let mut system_tasks = Vec::new();
            system_tasks
                .try_reserve_exact(self.signal_count)
                .map_err(PrepareExitError::Allocation)?;
            self.producer.get_or_init(InboxProducer::permanently_closed);
            return Ok((
                Vec::new(),
                PreparedExitSignals {
                    relationships,
                    system_tasks,
                },
            ));
        };
        let mut staged = producer
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let admitted_nif_sends = producer.nif_send_reservations.load(Ordering::Relaxed);
        let staged_signals = staged
            .iter()
            .filter(|entry| matches!(entry, StagedEntry::Signal(_)))
            .count();
        let reserved_nif_entries = admitted_nif_sends
            .checked_mul(2)
            .ok_or(PrepareExitError::CapacityOverflow)?;
        staged
            .try_reserve(reserved_nif_entries)
            .map_err(PrepareExitError::Allocation)?;
        let inner_entries = staged
            .len()
            .checked_add(reserved_nif_entries)
            .ok_or(PrepareExitError::CapacityOverflow)?;
        self.entries
            .try_reserve(inner_entries)
            .map_err(PrepareExitError::Allocation)?;
        self.high_prio
            .try_reserve(staged_signals)
            .map_err(PrepareExitError::Allocation)?;
        let signal_bound = self
            .signal_count
            .checked_add(staged_signals)
            .ok_or(PrepareExitError::CapacityOverflow)?;
        let mut relationships = Vec::new();
        relationships
            .try_reserve_exact(signal_bound)
            .map_err(PrepareExitError::Allocation)?;
        let mut system_tasks = Vec::new();
        system_tasks
            .try_reserve_exact(signal_bound)
            .map_err(PrepareExitError::Allocation)?;

        producer.closed.store(true, Ordering::Relaxed);
        while producer.nif_send_reservations.load(Ordering::Relaxed) != 0 {
            staged = producer
                .nif_send_reservations_drained
                .wait(staged)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        producer.staged_len.store(0, Ordering::Release);
        producer.staged_messages.store(0, Ordering::Release);
        producer.staged_signals.store(0, Ordering::Release);
        Ok((
            std::mem::take(&mut *staged),
            PreparedExitSignals {
                relationships,
                system_tasks,
            },
        ))
    }

    /// Push a single already-taken staged entry into the inner arrival-ordered
    /// deque (message or non-high-priority signal at the tail, high-prio kill to
    /// the preempt queue) -- the per-entry counterpart of [`Inbox::ingest`], for
    /// the routing caller ([`Inbox::take_staged`]) that has to handle messages
    /// specially but folds signals verbatim. A staged priority message
    /// (EEP-76) folds via [`Inbox::push_priority_message`] into the front
    /// prefix; an ordinary message tail-appends.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn fold_entry(&mut self, entry: StagedEntry) {
        match entry {
            StagedEntry::Message {
                term,
                token,
                priority: false,
            } => self.push_message(term.into_term(), token.into_token()),
            StagedEntry::Message {
                term,
                token,
                priority: true,
            } => self.push_priority_message(term.into_term(), token.into_token()),
            StagedEntry::Signal(signal) => self.push_signal((*signal).into_signal()),
        }
    }

    /// Fold every staged entry into the inner arrival-ordered deque, in the
    /// producer-arrival order the staging buffer recorded.
    ///
    /// Consumer-side: the owning scheduler calls this before each receive scan /
    /// signal drain, so the inner `entries` is the COMPLETE arrival-ordered
    /// queue at scan time and every existing message/signal helper (the
    /// selective-receive `save_ptr` scan, the in-place signal->message fold, the
    /// high-priority preempt) operates over it UNCHANGED. The fold reuses
    /// [`Inbox::push_message`] / [`Inbox::push_signal`], so it is behaviourally
    /// a deferred batch of those calls. Arrival order, message accounting, and
    /// high-priority routing are all identical to a directly-pushed entry.
    ///
    /// `save_ptr` is deliberately untouched: a staged entry folds in at the
    /// TAIL (it arrived after everything already in `entries`), and appending at
    /// the tail never disturbs a save pointer that addresses an
    /// already-scanned-or-parked position -- exactly the invariant a direct
    /// `push_message` between receives relies on (BEAM's `m_buf` optimisation).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest(&mut self) {
        // With no published producer (`+S 1`), this is a no-op. Once a producer
        // exists, take the whole staged buffer, then route it lock-free.
        for entry in self.take_staged() {
            match entry {
                StagedEntry::Message {
                    term,
                    token,
                    priority: false,
                } => self.push_message(term.into_term(), token.into_token()),
                StagedEntry::Message {
                    term,
                    token,
                    priority: true,
                } => self.push_priority_message(term.into_term(), token.into_token()),
                StagedEntry::Signal(signal) => self.push_signal((*signal).into_signal()),
            }
        }
    }

    // -- internal helpers ---------------------------------------------------

    /// Physical index of the first message entry at or after `start`, if any.
    #[inline]
    fn first_message_index_from(&self, start: usize) -> Option<usize> {
        (start..self.entries.len()).find(|&i| matches!(self.entries[i], InboxEntry::Message { .. }))
    }

    #[inline]
    fn add_message_counts(&mut self, count: usize, gc_roots: usize) {
        self.message_counts.add(count, gc_roots);
    }

    #[inline]
    fn remove_message_counts(&mut self, count: usize, gc_roots: usize) {
        self.message_counts.remove(count, gc_roots);
    }

    // -- message side -------------------------------------------------------

    /// Append a message (with optional boxed token) at the tail, in arrival
    /// order relative to any signals already queued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_message(&mut self, term: Term, token: MsgToken) {
        self.push_message_with_residency(term, token, false);
    }

    /// Residency-aware tail append: like [`Self::push_message`], but records
    /// whether the message lives in an off-heap fragment (`off_heap == true`,
    /// the `message_queue_data => off_heap` mode) so
    /// [`Self::visit_roots_mut`] can exclude it from the receiver's GC rootset.
    /// The choke point is
    /// `Process::copy_message_home`: it
    /// copies the term into the off-heap arena iff the flag is set, and the
    /// caller ([`Process::push_msg_token`](crate::Process::push_msg_token))
    /// passes the same residency here, so the marker and the actual storage can
    /// never disagree. `off_heap == false` is the on-heap default every other
    /// caller (tests, the legacy [`Self::ingest`] fold) gets.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_message_with_residency(&mut self, term: Term, token: MsgToken, off_heap: bool) {
        self.add_message_counts(1, message_gc_root_count(&token, off_heap));
        self.entries.push_back(InboxEntry::Message {
            term,
            token,
            off_heap,
        });
    }

    /// Insert a *priority message* (EEP-76) at the tail of the priority prefix,
    /// ahead of every ordinary message and every queued signal.
    ///
    /// The insertion point is physical index `prio_count` -- "after the last
    /// accepted priority message" (OTP `erl_proc_sig_queue.c` `insert_prio_msg`).
    /// FIFO within the priority class is therefore preserved (each new priority
    /// message lands after its predecessors), and the whole priority prefix sits
    /// ahead of ordinary traffic, so a `receive` -- which always scans from the
    /// front -- matches priority messages first.
    ///
    /// The insert shifts every following entry right by one; the two positional
    /// bookkeeping cursors are corrected to keep addressing the same logical
    /// slots:
    ///
    /// - `save_ptr` (selective-receive scan floor): if the insert lands strictly
    ///   before it, the save pointer is reset back to the insertion index so the
    ///   currently-suspended `receive` re-scans and can match the new priority
    ///   message. This mirrors OTP's `FS_SET_SAVE_INFO_FIRST` handling
    ///   (`erl_proc_sig_queue.c`: "We must set the save pointer otherwise we might
    ///   miss to match out this prio message"). Messages between the reset point
    ///   and the old save pointer were already rejected by this receive and
    ///   re-reject identically -- match results are a pure function of the term --
    ///   so the redundant rescan is harmless and never double-matches.
    /// - `signal_floor` (signal-free-prefix lower bound): a message inserted
    ///   strictly below it shifts the bound right by one; it stays a valid lower
    ///   bound (the prefix remains signal-free).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_priority_message(&mut self, term: Term, token: MsgToken) {
        self.push_priority_message_with_residency(term, token, false);
    }

    /// Residency-aware counterpart of [`Self::push_priority_message`] (see
    /// [`Self::push_message_with_residency`] for the `off_heap` marker's role):
    /// an EEP-76 priority message delivered to an `off_heap`-mode receiver is
    /// still stored in an off-heap fragment and excluded from the GC rootset.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_priority_message_with_residency(
        &mut self,
        term: Term,
        token: MsgToken,
        off_heap: bool,
    ) {
        let i = self.prio_count;
        self.add_message_counts(1, message_gc_root_count(&token, off_heap));
        self.entries.insert(
            i,
            InboxEntry::Message {
                term,
                token,
                off_heap,
            },
        );
        self.prio_count += 1;
        if i < self.save_ptr {
            self.save_ptr = i;
        }
        if i < self.signal_floor {
            self.signal_floor += 1;
        }
        self.debug_assert_prio_prefix();
    }

    /// Debug reconciliation for the priority prefix: it must fit within the
    /// message population and every entry inside it must be a message (signals
    /// append behind the prefix). Mirrors [`Self::debug_assert_signal_floor`].
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn debug_assert_prio_prefix(&self) {
        debug_assert!(
            self.prio_count <= self.message_len(),
            "prio_count {} exceeds message_len {}",
            self.prio_count,
            self.message_len()
        );
        debug_assert!(
            self.entries
                .iter()
                .take(self.prio_count)
                .all(|e| matches!(e, InboxEntry::Message { .. })),
            "a Signal exists inside the priority prefix {}",
            self.prio_count
        );
    }

    /// Test-only: current length of the priority-message prefix.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn prio_count(&self) -> usize {
        self.prio_count
    }

    /// Decrement the priority prefix if the entry removed at physical index `i`
    /// was inside it (a priority message consumed / flushed / swept). Signals
    /// live at `i >= prio_count`, so a signal drain leaves the prefix untouched.
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn shrink_prio_prefix_on_remove(&mut self, i: usize) {
        if i < self.prio_count {
            self.prio_count -= 1;
        }
    }

    /// Number of queued messages (excludes signals).
    pub fn message_len(&self) -> usize {
        self.message_counts.message_len()
    }

    /// Exact O(1) capacity needed for the legacy inbox portion of a process GC
    /// root set. On-heap message terms and token labels count; detached signals
    /// and off-heap message fragments do not.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn gc_root_capacity_hint(&self) -> usize {
        self.message_counts.gc_root_count()
    }

    /// Exact resident payload and live-label counts without exposing entries.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_root_counts(&self) -> (usize, usize) {
        let payloads = self.message_counts.message_len();
        let roots = self.message_counts.gc_root_count();
        let labels = roots
            .checked_sub(payloads)
            .expect("resident inbox roots include every message payload");
        (payloads, labels)
    }

    /// Count every resident signal root by its exact inbox role.
    ///
    /// Signals are cold relative to messages, so the immutable inventory walk
    /// follows the accepted signal set instead of retaining a second mutable
    /// category ledger beside the signal queue.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_signal_root_counts(&self, mut count: impl FnMut(InboxRootKind)) {
        for signal in self.signal_iter() {
            signal.execution_root_count(|kind| count(inbox_signal_root_kind(kind)));
        }
    }

    /// Messages admitted to this process across both the scheduler-owned
    /// inbox and its cross-scheduler staging buffer.
    pub fn pending_message_len(&self) -> usize {
        self.message_len()
            + self
                .producer
                .get()
                .map_or(0, |producer| producer.message_len())
    }

    /// Whether the inbox holds no messages (signals may still be queued).
    pub fn message_is_empty(&self) -> bool {
        self.message_len() == 0
    }

    /// Whether the current receive has a message left to scan.
    ///
    /// This differs from [`Self::message_is_empty`]: a selective receive may
    /// be parked with older messages still in the inbox after rejecting every
    /// one of them. A message appended after that scan sits at or beyond the
    /// save pointer and makes this return `true`; the rejected prefix does not.
    pub fn has_unscanned_message(&self) -> bool {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.priority_save_ptr < self.priority_messages.len() {
            return true;
        }
        self.first_message_index_from(self.save_ptr).is_some()
    }

    /// The current selective-receive save-pointer position (a physical index
    /// into the entry deque). Primarily for testing / diagnostics.
    pub fn save_ptr(&self) -> usize {
        self.save_ptr
    }

    /// Total number of entries (messages AND signals) currently in the unified
    /// arrival-ordered deque. Diagnostics only (alias_trace timeline capture).
    pub fn entry_count(&self) -> usize {
        self.entries.len() + {
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.priority_messages.len()
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                0
            }
        }
    }

    /// Selective-receive scan with BEAM save-pointer semantics, over the
    /// message entries of the unified deque.
    ///
    /// Scans from the save pointer toward the tail, skipping signal entries.
    /// On the first matching message: removes it, resets the save pointer to 0,
    /// returns [`RecvResult::Consumed`]. On no match: advances the save pointer
    /// to the end of the deque and returns [`RecvResult::NoMatch`]. The matched
    /// message's token is dropped (the token-aware path is
    /// [`Inbox::consume_current_message`]); the callers of this entry point
    /// carry no seq_trace token.
    ///
    /// # Panics
    ///
    /// Never in practice: the internal `remove` is at an index `i` the loop
    /// just read from `self.entries`, so it is always in-bounds, and the
    /// entry at `i` was matched as `InboxEntry::Message` one line above, so
    /// it cannot come back as a `Signal`. Both are invariants of this
    /// function's own scan, not caller-controllable state.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_receive<F>(&mut self, matcher: F) -> RecvResult
    where
        F: Fn(&Term) -> bool,
    {
        let start = self.save_ptr;
        for i in start..self.entries.len() {
            if let InboxEntry::Message { term, .. } = &self.entries[i]
                && matcher(term)
            {
                let InboxEntry::Message {
                    term,
                    token,
                    off_heap,
                } = self.entries.remove(i).expect("index is in-bounds")
                else {
                    unreachable!("index matched Message above")
                };
                self.remove_message_counts(1, message_gc_root_count(&token, off_heap));
                self.save_ptr = 0;
                if i < self.signal_floor {
                    self.signal_floor -= 1;
                }
                self.shrink_prio_prefix_on_remove(i);
                return RecvResult::Consumed(term);
            }
        }
        // No match: advance the save pointer to the current end so the next
        // scan skips already-rejected messages (BEAM `m_buf` optimisation).
        self.save_ptr = self.entries.len();
        RecvResult::NoMatch
    }

    /// Monotone count of entries removed via `Inbox::remove_entry` since this
    /// inbox was created. A mailbox-await snapshots this so a removal below its
    /// watermark forces a conservative full re-scan.
    pub fn removals(&self) -> u64 {
        self.removals
    }

    /// Native selective-receive scan ([`crate::MailboxAwaitState`]):
    /// remove and return the first MESSAGE at or after `watermark` whose term
    /// carries one of `refs` at the fixed OTP reply position, leaving every other
    /// entry, and the selective-receive `save_ptr` position, in place.
    ///
    /// Unlike [`Inbox::try_receive`] this does NOT reset `save_ptr` to 0 on a
    /// hit: it removes through `Inbox::remove_entry`, whose only save-pointer
    /// effect is the shift-adjust for a removal below it. A plain selective
    /// receive in progress therefore keeps its position across an await removal.
    /// Matching is ref-EQUALITY at fixed positions ONLY (no user predicates in
    /// the scheduler inbox path): position 0 of a 2-tuple (`{Ref, Reply}`) and
    /// position 1 of a 3-or-more-tuple (`{'DOWN', Ref, ..}`, `{timeout, Ref, ..}`).
    ///
    /// On no match, `new_watermark` is the current entry count -- the steady-state
    /// next scan starts there (O(new arrivals)), unless the caller observes the
    /// [`Inbox::removals`] counter moved and restarts from 0.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_matching(&mut self, refs: &[Ref], watermark: usize) -> TakeMatching {
        let start = watermark.min(self.entries.len());
        for i in start..self.entries.len() {
            if let InboxEntry::Message { term, .. } = &self.entries[i]
                && mailbox_await_ref_match(term, refs)
            {
                let InboxEntry::Message { term, token, .. } = self.remove_entry(i) else {
                    unreachable!("index matched Message above")
                };
                // `remove_entry` adjusts positional state and exact message/root
                // accounting for the message it removed.
                return TakeMatching::Matched { term, token };
            }
        }
        TakeMatching::NoMatch {
            new_watermark: self.entries.len(),
        }
    }

    /// Peek at the current selective-receive candidate message without removing
    /// it: the first message entry at or after the save pointer.
    ///
    /// Used by `loop_rec` to load the candidate into a register. Returns `None`
    /// when no message remains at or after the save pointer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn peek_current(&self) -> Option<&Term> {
        let i = self.first_message_index_from(self.save_ptr)?;
        match &self.entries[i] {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => unreachable!("first_message_index_from yields a Message"),
        }
    }

    /// Advance the save pointer past the current candidate message.
    ///
    /// Called by `loop_rec_end` when the candidate did not match. The pointer
    /// moves to just past the current message (skipping any intervening signal
    /// entries), so the next `loop_rec` sees the following message.
    pub fn advance_save(&mut self) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.priority_save_ptr < self.priority_messages.len() {
            self.priority_save_ptr += 1;
            return;
        }
        self.save_ptr = match self.first_message_index_from(self.save_ptr) {
            Some(i) => i + 1,
            None => self.entries.len(),
        };
    }

    /// Remove the current candidate message (the first message at or after the
    /// save pointer) and return its boxed token, resetting the save pointer to
    /// the head.
    ///
    /// Returns `Some(token)` (a three-state [`MsgToken`]) when a message was
    /// removed, or `None` when there was no current message. This is the
    /// token-aware counterpart of `loop_rec`'s `remove_message`; the message
    /// and its token are excised together, so no positional-lockstep companion
    /// queue can desync.
    ///
    /// # Panics
    ///
    /// Never in practice: `i` comes from `Inbox::first_message_index_from`,
    /// which only ever returns an in-bounds index of an `InboxEntry::Message`,
    /// so the `remove` cannot miss and the entry cannot come back as a
    /// `Signal`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn consume_current_message(&mut self) -> Option<MsgToken> {
        let i = self.first_message_index_from(self.save_ptr)?;
        let InboxEntry::Message {
            token, off_heap, ..
        } = self.entries.remove(i).expect("in-bounds")
        else {
            unreachable!("first_message_index_from yields a Message")
        };
        self.remove_message_counts(1, message_gc_root_count(&token, off_heap));
        self.save_ptr = 0;
        if i < self.signal_floor {
            self.signal_floor -= 1;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.shrink_prio_prefix_on_remove(i);
        Some(token)
    }

    /// Remove the current candidate message, discarding its token.
    ///
    /// The token-agnostic shim for callers that never carry a seq_trace token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn consume_current(&mut self) {
        let _ = self.consume_current_message();
    }

    /// Reset the save pointer to the head of the queue (post-timeout rescan).
    pub fn reset_save(&mut self) {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.priority_save_ptr = 0;
        }
        self.save_ptr = 0;
    }

    /// Borrowing iterator over the queued message terms in arrival order
    /// (signals skipped). Non-consuming; does not touch the save pointer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn message_iter(&self) -> impl Iterator<Item = &Term> {
        self.entries.iter().filter_map(|e| match e {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Snapshot of all message terms (arrival order), heap-independent under the
    /// C4 flip so introspection callers can hold the result past the owning
    /// process's next GC. Mirrors the prior `Mailbox::peek_all`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn peek_all(&self) -> Vec<Term> {
        #[cfg(feature = "unsafe-arena")]
        {
            self.message_iter()
                .map(|t| t.copy_into(&mut dreamvm_term::Arena::off_heap()))
                .collect()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            self.message_iter().cloned().collect()
        }
    }

    /// Visit every ON-HEAP message entry's in-place-rewritable GC root slots.
    ///
    /// The visitor receives the message and, when present, its arbitrary
    /// sequential-trace label. These are the on-heap message-queue roots OTP's
    /// `setup_rootset` lists; the copying collector rewrites each slot's
    /// relocated pointer in place.
    ///
    /// Two classes are deliberately absent:
    ///
    /// - **Signal-carried terms:** detached off-heap at enqueue
    ///   (`Process::push_signal`), so they are heap-independent and not roots --
    ///   identical to the pre-unification rootset.
    /// - **`off_heap`-fragment messages** (`message_queue_data => off_heap`):
    ///   `Process::copy_message_home`
    ///   copied them into heap-independent `Box`/`Arc`-RAII off-heap cells, NOT
    ///   the receiver's young `Region`. They are owned (and freed on consume) by
    ///   the [`InboxEntry`], so they need no root for liveness, and they hold no
    ///   pointer into the young from-space, so the collector has nothing to
    ///   relocate in them. Excluding them is the OTP off-heap message-queue
    ///   benefit -- a high-mailbox `off_heap` process pays ZERO GC-scan cost for
    ///   its queued messages -- and it is UAF-safe by construction: the marker
    ///   is set per-message at delivery, so an on-heap message delivered before a
    ///   runtime switch to `off_heap` stays a root and is relocated correctly.
    ///   Under the flip-OFF reference collector every marker is `false`, so this
    ///   yields the identical set to the pre-change rootset.
    ///
    /// # Panics
    ///
    /// Panics if the packed root count has drifted from the entries visited.
    /// This indicates an internal inbox mutation invariant violation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn visit_roots_mut<'a>(
        &'a mut self,
        mut visit: impl FnMut(InboxRootKind, &'a mut Term),
    ) -> InboxFragmentRootAuthority {
        let Self {
            entries,
            high_prio,
            save_ptr,
            prio_count,
            message_counts,
            signal_count,
            signal_floor,
            removals,
            producer,
        } = self;
        let _: &mut VecDeque<InboxEntry> = entries;
        let _: &mut VecDeque<Signal> = high_prio;
        let _: &mut usize = save_ptr;
        let _: &mut usize = prio_count;
        let _: &mut InboxMessageCounts = message_counts;
        let _: &mut usize = signal_count;
        let _: &mut usize = signal_floor;
        let _: &mut u64 = removals;
        let _: &mut OnceLock<Arc<InboxProducer>> = producer;
        let _: fn(&Signal) = Signal::assert_detached_root_contract;
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
        let _: fn(&MsgToken) = MsgToken::assert_gc_field_contract;
        let mut visited_roots = 0usize;
        for entry in entries {
            match entry {
                InboxEntry::Message {
                    term,
                    token,
                    off_heap: false,
                } => {
                    visit(InboxRootKind::Message, term);
                    visited_roots += 1;
                    if let MsgToken::Token(token) = token {
                        visit(InboxRootKind::SeqTraceLabel, &mut token.label);
                        visited_roots += 1;
                    }
                }
                InboxEntry::Message {
                    term: _term,
                    token: _token,
                    off_heap: true,
                } => {}
                InboxEntry::Signal(_signal) => {}
            }
        }
        assert_eq!(
            message_counts.gc_root_count(),
            visited_roots,
            "packed inbox GC root count drifted from the complete visitor"
        );
        InboxFragmentRootAuthority { _private: () }
    }

    /// Visit every resident message word and live sequential-trace label.
    ///
    /// The migration mailbox has no detached or `off_heap` inner arm. Every
    /// message contributes one payload slot and a live token contributes one
    /// additional label slot. The callback is higher-ranked at the caller and
    /// no word reference can be retained beyond the enumeration.
    ///
    /// # Panics
    ///
    /// Panics if the packed root count has drifted from the complete entry
    /// traversal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn visit_roots_mut(
        &mut self,
        mut visit: impl for<'slot> FnMut(InboxRootKind, &'slot mut ExecutionWord),
    ) -> InboxFragmentRootAuthority {
        let mut expected_signal_roots = 0usize;
        self.resident_signal_root_counts(|_| {
            expected_signal_roots = expected_signal_roots
                .checked_add(1)
                .expect("resident signal root count overflowed");
        });
        let Self {
            publication_identity,
            entries,
            priority_messages,
            high_prio,
            save_ptr,
            priority_save_ptr,
            message_counts,
            signal_count,
            signal_floor,
            removals,
            producer,
        } = self;
        let _: &mut InboxPublicationIdentity = publication_identity;
        let _: &mut VecDeque<InboxEntry> = entries;
        let _: &mut VecDeque<InboxEntry> = priority_messages;
        let _: &mut VecDeque<Signal> = high_prio;
        let _: &mut usize = save_ptr;
        let _: &mut usize = priority_save_ptr;
        let _: &mut InboxMessageCounts = message_counts;
        let _: &mut usize = signal_count;
        let _: &mut usize = signal_floor;
        let _: &mut u64 = removals;
        let _: &mut OnceLock<Arc<InboxProducer>> = producer;
        let _: fn(&Signal) = Signal::assert_detached_root_contract;
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
        let mut visited_roots = 0usize;
        for entry in priority_messages.iter_mut().chain(entries.iter_mut()) {
            match entry {
                InboxEntry::Message { term, token } => {
                    visit(InboxRootKind::Message, term);
                    visited_roots += 1;
                    if let ResidentInboxMsgToken::Token(token) = token {
                        token.metadata.retain_scalar_contract();
                        visit(InboxRootKind::SeqTraceLabel, &mut token.label);
                        visited_roots += 1;
                    }
                }
                InboxEntry::Signal(signal) => {
                    signal.visit_execution_roots_mut(|kind, slot| {
                        visit(inbox_signal_root_kind(kind), slot);
                        visited_roots += 1;
                    });
                }
            }
        }
        for signal in high_prio {
            signal.visit_execution_roots_mut(|kind, slot| {
                visit(inbox_signal_root_kind(kind), slot);
                visited_roots += 1;
            });
        }
        assert_eq!(
            message_counts
                .gc_root_count()
                .checked_add(expected_signal_roots)
                .expect("resident inbox root count overflowed"),
            visited_roots,
            "resident inbox root census drifted from the complete execution-word visitor"
        );
        InboxFragmentRootAuthority { _private: () }
    }

    /// Drain all message terms in arrival order, consuming the message portion
    /// of the inbox. Signals (and the high-priority queue) are discarded.
    /// Process-teardown only; not a BEAM-observable operation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn drain_messages(self) -> impl Iterator<Item = Term> {
        self.entries.into_iter().filter_map(|e| match e {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Remove the first message (in arrival order) whose term satisfies `pred`,
    /// carrying its token away with it, and reset the save pointer. Returns
    /// `true` if a message was removed.
    ///
    /// Backs `demonitor(Ref, [flush])`'s already-converted-DOWN scrub. Because
    /// the token rides the entry, no parallel-queue bookkeeping is needed.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn flush_first_matching_message<F>(&mut self, pred: F) -> bool
    where
        F: Fn(&Term) -> bool,
    {
        let found = self.entries.iter().position(|e| match e {
            InboxEntry::Message { term, .. } => pred(term),
            InboxEntry::Signal(_) => false,
        });
        if let Some(i) = found {
            let Some(removed) = self.entries.remove(i) else {
                return false;
            };
            let InboxEntry::Message {
                token, off_heap, ..
            } = removed
            else {
                unreachable!("position matched a Message")
            };
            self.remove_message_counts(1, message_gc_root_count(&token, off_heap));
            self.save_ptr = 0;
            if i < self.signal_floor {
                self.signal_floor -= 1;
            }
            self.shrink_prio_prefix_on_remove(i);
            true
        } else {
            false
        }
    }

    /// Synchronous self-mailbox sweep in receive order.
    ///
    /// `decide` visits every message, skipping signals. Kept messages and all
    /// signals retain their relative arrival order; removed messages are
    /// returned in receive order with their chosen action. The full rewrite
    /// resets the selective-receive save pointer to the head.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn sweep<F, D>(&mut self, mut decide: D) -> Vec<SweepRemoval<F>>
    where
        D: FnMut(&Term) -> SweepAction<F>,
    {
        let old = std::mem::take(&mut self.entries);
        let mut removed = Vec::new();
        let mut kept = VecDeque::with_capacity(old.len());
        let mut first_signal = None;
        let mut msg_index = 0usize;
        // The priority prefix is signal-free, so its messages are exactly the
        // first `prio_count` messages by ordinal. A swept message whose ordinal
        // falls in that range was a priority message and must shrink the prefix.
        let prio_count = self.prio_count;
        for entry in old {
            match entry {
                InboxEntry::Message {
                    term,
                    token,
                    off_heap,
                } => match decide(&term) {
                    SweepAction::Keep => {
                        kept.push_back(InboxEntry::Message {
                            term,
                            token,
                            off_heap,
                        });
                        msg_index += 1;
                    }
                    action => {
                        removed.push(SweepRemoval { term, action });
                        self.remove_message_counts(1, message_gc_root_count(&token, off_heap));
                        if msg_index < prio_count {
                            self.prio_count -= 1;
                        }
                        msg_index += 1;
                    }
                },
                // Signals are not swept. Recompute the scan floor while
                // rebuilding: removed messages may shift a later signal below
                // the previous physical index.
                signal @ InboxEntry::Signal(_) => {
                    first_signal.get_or_insert(kept.len());
                    kept.push_back(signal);
                }
            }
        }
        self.entries = kept;
        self.save_ptr = 0;
        self.signal_floor = first_signal.unwrap_or(self.entries.len());
        removed
    }

    // -- token introspection (seq_trace) -----------------------------------

    /// The boxed token of the `n`th message (arrival order, signals skipped),
    /// or `None` if there is no such message. The outer `Option` is "is there
    /// an `n`th message", the inner is "does it carry a token".
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn message_token(&self, n: usize) -> Option<Option<&SeqTraceToken>> {
        self.message_iter_entries()
            .nth(n)
            .map(|token| token.installable())
    }

    /// Iterate the per-message token slots in arrival order (signals skipped).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn message_iter_entries(&self) -> impl Iterator<Item = &MsgToken> {
        self.entries.iter().filter_map(|e| match e {
            InboxEntry::Message { token, .. } => Some(token),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Clear the seq_trace token on every queued message (backs
    /// `system_flag(reset_seq_trace, true)`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn clear_message_tokens(&mut self) {
        let mut removed_roots = 0usize;
        for entry in self.entries.iter_mut() {
            if let InboxEntry::Message {
                token, off_heap, ..
            } = entry
            {
                // OTP clears a queued message's token to `am_undefined` (PRESERVE),
                // not `NIL`: `erts_proc_sig_clear_seq_trace_tokens` ->
                // `ERTS_CLEAR_SEQ_TOKEN_VALUE` (`erl_proc_sig_queue.c:82`).
                if !*off_heap && matches!(token, MsgToken::Token(_)) {
                    removed_roots += 1;
                }
                *token = MsgToken::Undefined;
            }
        }
        self.remove_message_counts(0, removed_roots);
    }

    // -- signal side --------------------------------------------------------

    /// Enqueue a signal, routing a direct kill to the high-priority queue and
    /// every other signal to the arrival-ordered deque (after any messages
    /// already queued). Does NOT detach the signal's terms -- detach is the
    /// caller's responsibility (`Process::push_signal`), matching the prior
    /// `SignalQueue::push`.
    pub fn push_signal(&mut self, signal: Signal) {
        if is_high_priority(&signal) {
            self.high_prio.push_back(signal);
        } else {
            self.entries.push_back(InboxEntry::Signal(Box::new(signal)));
        }
        self.signal_count += 1;
    }

    /// Remove the entry at physical index `i`, keeping the message-scan save
    /// pointer pinned to the same logical position.
    ///
    /// The save pointer is a physical index into `entries`. Removing an entry
    /// strictly before it shifts every following entry (the message it points
    /// at) down by one, so the pointer must decrement to keep addressing the
    /// same message. Removing an entry at or after the save pointer leaves it
    /// untouched. This is what lets a signal be drained from the middle of the
    /// deque without stranding the save pointer past a yet-to-be-scanned
    /// message -- the failure mode the two-container split could never hit
    /// (signals lived in a separate queue, so draining one never disturbed the
    /// mailbox save pointer).
    fn remove_entry(&mut self, i: usize) -> InboxEntry {
        let entry = self.entries.remove(i).expect("index in-bounds");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let InboxEntry::Message {
            token, off_heap, ..
        } = &entry
        {
            self.remove_message_counts(1, message_gc_root_count(token, *off_heap));
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if let InboxEntry::Message { token, .. } = &entry {
            self.remove_message_counts(1, message_gc_root_count(token));
        }
        // v0.8 A5: bump the removals counter so a live mailbox-await watermark
        // (a physical index this shift-adjust does NOT reach) knows to re-scan.
        self.removals = self.removals.wrapping_add(1);
        if i < self.save_ptr {
            self.save_ptr -= 1;
        }
        if i < self.signal_floor {
            self.signal_floor -= 1;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.shrink_prio_prefix_on_remove(i);
        entry
    }

    /// Debug reconciliation for [`Self::signal_floor`]: the prefix below the
    /// floor must contain no signal. Runs in every signal scanner (debug builds
    /// only), mirroring the `signal_count` oracle -- a missed floor adjustment
    /// trips here, at the site, instead of surfacing as a stranded signal.
    #[inline]
    fn debug_assert_signal_floor(&self) {
        debug_assert!(
            self.signal_floor <= self.entries.len(),
            "signal_floor {} exceeds entries len {}",
            self.signal_floor,
            self.entries.len()
        );
        debug_assert!(
            self.entries
                .iter()
                .take(self.signal_floor)
                .all(|e| matches!(e, InboxEntry::Message { .. })),
            "a Signal exists below signal_floor {}",
            self.signal_floor
        );
    }

    /// Dequeue the next signal in drain order: the high-priority queue first,
    /// then the FIRST signal entry in arrival order from the deque. Returns
    /// `None` when no signal is pending.
    ///
    /// Removing the signal from its arrival slot preserves the relative order
    /// of the surrounding messages and remaining signals.
    pub fn next_signal(&mut self) -> Option<Signal> {
        if let Some(sig) = self.high_prio.pop_front() {
            self.signal_count -= 1;
            return Some(sig);
        }
        if self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let i = (self.signal_floor..self.entries.len())
            .find(|&i| matches!(self.entries[i], InboxEntry::Signal(_)))?;
        // Everything before `i` is messages; the removal shifts nothing below
        // it, so `i` is the new floor (remove_entry's `i < floor` adjust does
        // not fire -- floor <= i).
        self.signal_floor = i;
        match self.remove_entry(i) {
            InboxEntry::Signal(sig) => {
                self.signal_count -= 1;
                Some(*sig)
            }
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// Pop the next high-priority signal (a direct kill), if any.
    ///
    /// High-priority signals live OUTSIDE the arrival-ordered deque -- a direct
    /// kill legitimately preempts queued messages and signals -- so draining one
    /// never touches the deque or the save pointer. A kill is untrappable, so it
    /// never converts to a message; the caller terminates the owner and is done.
    pub fn pop_high_prio_signal(&mut self) -> Option<Signal> {
        let sig = self.high_prio.pop_front();
        if sig.is_some() {
            self.signal_count -= 1;
        }
        sig
    }

    /// Whether a direct-kill lane entry must preempt ordinary owner service.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_high_priority_signal(&self) -> bool {
        !self.high_prio.is_empty()
    }

    /// Whether the arrival-ordered signal lane retains selected system work.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_system_task_signal(&self) -> bool {
        self.signal_iter().any(|signal| {
            matches!(
                signal,
                Signal::SystemTask { .. } | Signal::InternalSystemTask { .. }
            )
        })
    }

    /// Take the first arrival-ordered signal entry out of the deque for
    /// draining, returning its physical `index` alongside the owned [`Signal`].
    ///
    /// The removal is a PLAIN [`VecDeque::remove`] that deliberately does NOT
    /// adjust the save pointer. The caller drains the signal and then settles
    /// the slot exactly once, which is what keeps the save-pointer arithmetic
    /// trivial and free of off-by-one:
    ///
    /// - [`Inbox::convert_signal_in_place`] re-inserts the converted message at
    ///   the SAME `index`. The plain remove shifted every following entry down
    ///   by one; the insert shifts them back. The two are positionally inverse,
    ///   so the net layout is the original with the signal replaced by its
    ///   message in place, and the save pointer -- untouched by both -- still
    ///   addresses the same physical slot. This mirrors OTP `convert_to_msg`'s
    ///   `*next_sig = msg`.
    /// - [`Inbox::discard_signal_slot`] settles a non-converting signal (the
    ///   monitor/link/unlink mutations, or a silenced / discarded exit/down) by
    ///   applying the removal's deferred save-pointer adjustment.
    ///
    /// Deferring the adjustment off the removal is what lets the convert path be
    /// a true in-place swap while the discard path keeps the prior
    /// `Inbox::remove_entry` save-pointer semantics, with no double-adjust to
    /// get wrong at the `index == save_ptr - 1` boundary.
    ///
    /// # Panics
    ///
    /// Never in practice: `i` is produced by scanning `self.entries` for a
    /// `Signal` entry immediately above, so the `remove` at `i` is always
    /// in-bounds and always yields `InboxEntry::Signal`.
    pub fn take_next_queued_signal(&mut self) -> Option<(usize, Signal)> {
        if self.signal_count == self.high_prio.len() {
            // Every pending signal (if any) is high-priority; the deque scan
            // below could only miss. O(1) early-out for the common
            // nothing-queued slot.
            return None;
        }
        self.debug_assert_signal_floor();
        let i = (self.signal_floor..self.entries.len())
            .find(|&i| matches!(self.entries[i], InboxEntry::Signal(_)))?;
        // `i` becomes the new floor: the prefix stays signal-free after the
        // plain remove (which shifts only entries AFTER `i`). The in-place
        // conversion that usually follows advances it one further past the
        // message it inserts.
        self.signal_floor = i;
        match self.entries.remove(i).expect("index in-bounds") {
            InboxEntry::Signal(sig) => {
                self.signal_count -= 1;
                Some((i, *sig))
            }
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// Whether the next drainable ordinary signal is an introspection request.
    ///
    /// A pending direct kill remains ahead of every ordinary signal and makes
    /// this return false. The selected owner uses this immutable probe while
    /// the boxed request still occupies its exact arrival slot, then reserves
    /// every pending-holder destination before calling
    /// [`Self::take_next_selected_introspect_request`].
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_introspect_request(&self) -> bool {
        if !self.high_prio.is_empty() || self.signal_count == 0 {
            return false;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => {
                    Some(matches!(&**signal, Signal::IntrospectRequest { .. }))
                }
                InboxEntry::Message { .. } => None,
            })
            .unwrap_or(false)
    }

    /// Consume the preclassified request after every pending holder reserves.
    ///
    /// No allocation or user destructor occurs between removal and return.
    /// The vacated signal slot is settled before the move-only request leaves
    /// the inbox, preserving the receive save pointer and message cutoff.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_next_selected_introspect_request(&mut self) -> Option<crate::PendingIntrospect> {
        if !self.next_signal_is_selected_introspect_request() {
            return None;
        }
        let (index, signal) = self
            .take_next_queued_signal()
            .expect("the immutable request probe retains its exact signal slot");
        let Signal::IntrospectRequest {
            items,
            reply,
            observe_self_as_running,
        } = signal
        else {
            unreachable!("the immutable request probe retains its exact variant")
        };
        self.discard_signal_slot(index);
        Some(crate::PendingIntrospect {
            items,
            reply,
            observed_status: observe_self_as_running.then_some(crate::ProcessStatus::Running),
        })
    }

    /// Whether the next drainable signal is one internal selected system task.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_internal_system_task(&self) -> bool {
        if !self.high_prio.is_empty() || self.signal_count == 0 {
            return false;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => {
                    Some(matches!(&**signal, Signal::InternalSystemTask { .. }))
                }
                InboxEntry::Message { .. } => None,
            })
            .unwrap_or(false)
    }

    /// Consume the preclassified internal task after holder reservation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_next_selected_internal_system_task(
        &mut self,
    ) -> Option<(SystemTaskKind, crate::PreparedResidentSignalDelivery)> {
        if !self.next_signal_is_selected_internal_system_task() {
            return None;
        }
        let (index, signal) = self
            .take_next_queued_signal()
            .expect("the internal system-task probe retains its exact signal slot");
        let Signal::InternalSystemTask { kind, reply } = signal else {
            unreachable!("the internal system-task probe retains its exact variant")
        };
        self.discard_signal_slot(index);
        Some((kind, reply))
    }

    /// Take the next arrival-ordered signal only when it is a deferred-message
    /// placeholder and no high-priority signal is pending.
    ///
    /// Native/taskless owners use this narrow probe before their ordinary
    /// signal fold. It leaves every other signal untouched so lifecycle work
    /// ahead of the placeholder retains its established drain semantics.
    ///
    /// # Panics
    ///
    /// Never in practice: `index` is produced by scanning `self.entries` for
    /// a `Signal` entry, and is re-read and removed at that same `index`
    /// before anything else can mutate the deque, so both the read and the
    /// `remove` always see `InboxEntry::Signal`.
    pub fn take_next_deferred_message_signal(&mut self) -> Option<(usize, u64)> {
        if !self.high_prio.is_empty() || self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let index = (self.signal_floor..self.entries.len())
            .find(|&i| matches!(self.entries[i], InboxEntry::Signal(_)))?;
        let InboxEntry::Signal(signal) = &self.entries[index] else {
            unreachable!("position matched a Signal")
        };
        let Signal::DeferredMessage { id } = signal.as_ref() else {
            return None;
        };
        let id = *id;
        self.signal_floor = index;
        let InboxEntry::Signal(_) = self.entries.remove(index).expect("index in-bounds") else {
            unreachable!("position matched a Signal")
        };
        self.signal_count -= 1;
        Some((index, id))
    }

    /// Fold a drained signal's converted message into the slot the signal
    /// occupied, mirroring OTP `convert_to_msg`'s `*next_sig = msg`.
    ///
    /// `index` is the slot [`Inbox::take_next_queued_signal`] removed the signal
    /// from. Re-inserting the message there reoccupies it: the take's plain
    /// remove and this insert are positionally inverse, so the net physical
    /// layout is the original with the signal now a message at its arrival
    /// position. The converted message therefore lands AHEAD of every message
    /// that arrived after the signal and BEHIND every message that arrived
    /// before it -- arrival order, not the tail.
    ///
    /// The save pointer, however, is NOT merely positionally invariant: the
    /// converted message is a BRAND-NEW mailbox message that the currently
    /// suspended selective `receive` has never inspected, so it must fall at or
    /// after the scan floor. If the fold lands the message strictly BEFORE the
    /// save pointer (the signal occupied a slot a prior miss-scan already parked
    /// past), the pointer is pulled back to the insertion index so the receive
    /// re-scans and can match it -- the same `FS_SET_SAVE_INFO_FIRST` correction
    /// [`Self::push_priority_message`] applies for an EEP-76 insert
    /// (`erl_proc_sig_queue.c`: "We must set the save pointer otherwise we might
    /// miss to match out this ... message"). Messages between the reset point
    /// and the old pointer were already rejected by this receive and re-reject
    /// identically (match is a pure function of the term), so the redundant
    /// rescan is harmless and never double-matches.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn convert_signal_in_place(&mut self, index: usize, term: Term, token: MsgToken) {
        self.convert_signal_in_place_with_residency(index, term, token, false);
    }

    /// Residency-aware counterpart of [`Self::convert_signal_in_place`]: a
    /// drained Exit/Down signal folded into a message for an `off_heap`-mode
    /// receiver lands in an off-heap fragment (its term took the same
    /// `Process::copy_message_home` path)
    /// and is excluded from the GC rootset. See
    /// [`Self::push_message_with_residency`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn convert_signal_in_place_with_residency(
        &mut self,
        index: usize,
        term: Term,
        token: MsgToken,
        off_heap: bool,
    ) {
        self.add_message_counts(1, message_gc_root_count(&token, off_heap));
        self.entries.insert(
            index,
            InboxEntry::Message {
                term,
                token,
                off_heap,
            },
        );
        // The converted message sits at `index`; everything at or below it is
        // messages, so the floor advances past it -- this is what makes the
        // steady-state (convert-in-arrival-order) scan O(1). (`index` below the
        // floor -- an insert into the signal-free prefix -- shifts it up by one,
        // which the same expression yields.)
        self.signal_floor = self.signal_floor.max(index) + 1;
        // Save-pointer floor: a converted message is new to the suspended
        // receive, so it must be scannable. If it folded in strictly before the
        // save pointer, pull the pointer back to it (the `FS_SET_SAVE_INFO_FIRST`
        // rule; the twin of `push_priority_message`'s adjustment). At or after
        // the pointer needs no correction -- the next scan already covers it.
        if index < self.save_ptr {
            self.save_ptr = index;
        }
    }

    /// Replace one drained signal slot with one or more ordinary messages.
    ///
    /// Deferred message construction uses this when a data delivery also emits
    /// its active-N passive notification. The messages stay adjacent at the
    /// placeholder's original arrival position and therefore remain ahead of
    /// every later inbox entry.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn convert_signal_in_place_many(
        &mut self,
        index: usize,
        messages: Vec<Term>,
        off_heap: bool,
    ) {
        debug_assert!(!messages.is_empty());
        let count = messages.len();
        if !off_heap {
            self.add_message_counts(count, count);
        } else {
            self.add_message_counts(count, 0);
        }
        for (offset, term) in messages.into_iter().enumerate() {
            self.entries.insert(
                index + offset,
                InboxEntry::Message {
                    term,
                    token: MsgToken::Undefined,
                    off_heap,
                },
            );
        }
        if count > 1 {
            // Replacing one slot with multiple entries shifts every later
            // physical index. A native mailbox-await watermark lives outside
            // the inbox, so make it conservatively restart its next scan.
            self.removals = self.removals.wrapping_add(1);
        }
        self.signal_floor = self.signal_floor.max(index) + count;
        if index < self.save_ptr {
            self.save_ptr = index;
        }
    }

    /// Restore a signal that yielded while being handled to the exact slot it
    /// occupied before [`Self::take_next_queued_signal`] removed it.
    pub fn restore_signal_in_place(&mut self, index: usize, signal: Signal) {
        self.entries
            .insert(index, InboxEntry::Signal(Box::new(signal)));
        self.signal_count += 1;
        self.signal_floor = self.signal_floor.min(index);
    }

    /// Settle a non-converting drained signal: apply the save-pointer
    /// adjustment the [`Inbox::take_next_queued_signal`] removal deferred.
    ///
    /// A signal removed strictly before the save pointer shifts the message the
    /// pointer addresses down by one, so the pointer must follow it down to keep
    /// addressing the same message -- the invariant `Inbox::remove_entry`
    /// maintains. A signal at or after the pointer leaves it untouched. `index`
    /// is the original removal index and the save pointer is still its pre-take
    /// value (the take did not adjust it), so this reproduces `remove_entry`'s
    /// condition exactly.
    pub fn discard_signal_slot(&mut self, index: usize) {
        if index < self.save_ptr {
            self.save_ptr -= 1;
        }
    }

    /// Whether any signal is pending (either queue).
    pub fn signal_is_empty(&self) -> bool {
        debug_assert_eq!(self.signal_count, self.scan_signal_len());
        self.signal_count == 0
    }

    /// Total number of pending signals across both queues.
    pub fn signal_len(&self) -> usize {
        debug_assert_eq!(self.signal_count, self.scan_signal_len());
        self.signal_count
    }

    /// Signals admitted to this process across both the scheduler-owned inbox
    /// and its cross-scheduler staging buffer.
    pub fn pending_signal_len(&self) -> usize {
        self.signal_count
            + self
                .producer
                .get()
                .map_or(0, |producer| producer.signal_len())
    }

    /// Test-only: the arrival-ordered kinds of the inner deque entries (`'m'`
    /// message, `'s'` signal), so a MIXED message/signal fold order is directly
    /// assertable in the co-residency-flip regressions. Excludes the
    /// high-priority (kill) lane, which legitimately preempts.
    #[cfg(test)]
    pub(crate) fn entry_kinds(&self) -> Vec<char> {
        self.entries
            .iter()
            .map(|e| match e {
                InboxEntry::Message { .. } => 'm',
                InboxEntry::Signal(_) => 's',
            })
            .collect()
    }

    /// O(n) ground-truth signal count over both queues -- the definition
    /// `signal_count` mirrors. Retained as the debug-build reconciliation oracle
    /// (a missed counter update trips the `debug_assert_eq!` above) and as the
    /// backing for the dedicated drift test.
    fn scan_signal_len(&self) -> usize {
        self.high_prio.len()
            + self
                .entries
                .iter()
                .filter(|e| matches!(e, InboxEntry::Signal(_)))
                .count()
    }

    /// Iterate queued signals in drain order (high-priority first, then the
    /// arrival-ordered deque signals). Read-only; does not consume.
    pub fn signal_iter(&self) -> impl Iterator<Item = &Signal> {
        self.high_prio
            .iter()
            .chain(self.entries.iter().filter_map(|e| match e {
                InboxEntry::Signal(s) => Some(&**s),
                InboxEntry::Message { .. } => None,
            }))
    }

    // These three exit predicates run on the receive/await readiness hot path
    // and each only ever answers `true` upon encountering an `Exit`/`PortExit`
    // in `signal_iter()`. But `signal_iter()` walks the whole arrival-ordered
    // `entries` deque -- which is message-dominated (ADR-0022 co-residency) --
    // to filter out the signals. On a process with a large mailbox and no
    // queued signals (the common case: a busy `receive` loop) that turns each
    // readiness check into an O(mailbox) scan, and the per-receive check makes
    // the whole loop O(n^2). The `signal_count == 0` gate short-circuits that
    // to O(1): no signals means no exit signal, so the answer is always
    // `false`. (Residual: a mailbox that is large *and* holds a few non-exit
    // signals still pays O(entries) here; a signal-only secondary index would
    // close that, tracked in the backlog.)

    /// Whether a queued exit signal would terminate the owner at its next
    /// drain, given `trap_exit`. See
    /// `signal_queue::pending_fatal_exit_over` for the decision table.
    pub fn pending_fatal_exit(&self, trap_exit: bool) -> bool {
        if self.signal_count == 0 {
            return false;
        }
        pending_fatal_exit_over(self.signal_iter(), trap_exit)
    }

    /// Whether a queued exit signal would be *observed* by the owner at its
    /// next drain (terminate, or with `trap_exit` become a message).
    pub fn has_pending_observable_exit(&self, trap_exit: bool) -> bool {
        if self.signal_count == 0 {
            return false;
        }
        has_pending_observable_exit_over(self.signal_iter(), trap_exit)
    }

    /// Whether a queued exit should interrupt an ordinary I/O trap.
    pub fn has_pending_trap_interrupt_exit(&self, trap_exit: bool) -> bool {
        if self.signal_count == 0 {
            return false;
        }
        has_pending_trap_interrupt_exit_over(self.signal_iter(), trap_exit)
    }

    /// Whether the ingested signal FIFO contains ordered liveness work.
    ///
    /// Scheduler callers use this only after the stable producer has been
    /// ingested by its routed wake. The scan therefore observes the same FIFO
    /// that the parked signal fold will consume.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn has_pending_process_liveness_barrier(&self) -> bool {
        self.signal_count != 0
            && self.signal_iter().any(|signal| {
                matches!(signal, Signal::IsProcessAlive { .. })
                    || matches!(signal, Signal::ProcessLivenessReply { .. })
            })
    }

    /// Remove the first `Signal::Down` whose `ref_id` matches `target_ref`
    /// (backs `demonitor(Ref, [flush])`'s in-flight-DOWN scrub). Down signals
    /// are never high-priority, so only the arrival-ordered deque is scanned.
    pub fn flush_down_signal(&mut self, target_ref: &Ref) {
        self.debug_assert_signal_floor();
        let pos = (self.signal_floor..self.entries.len()).find(|&i| {
            matches!(
                &self.entries[i],
                InboxEntry::Signal(s)
                    if matches!(&**s, Signal::Down { ref_id, .. } if ref_id == target_ref)
            )
        });
        if let Some(i) = pos {
            self.remove_entry(i);
            self.signal_count -= 1;
        }
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::signals::ExitReason;
    use dreamvm_term::{Pid, ReprView};
    use erly_symbols::{Atom, Pid as SymPid};

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    /// A contained panic that unwound while holding the staging mutex must not
    /// make the producer unusable for every later sender.
    ///
    /// The staging mutex is the cross-scheduler send door, so the next
    /// acquisition is another scheduler thread outside any `catch_unwind`. Its
    /// critical sections push into or `mem::take` a `Vec` and touch atomics,
    /// so poison carries no information; see the "Mutex poisoning" section of
    /// `docs/stewardship/resilience.md`.
    #[test]
    fn a_poisoned_staging_mutex_still_accepts_and_yields_staged_entries() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        producer.stage_message_token(int(1), MsgToken::Undefined, false);

        let poisoner = Arc::clone(&producer);
        let panicked = std::thread::spawn(move || {
            let _guard = poisoner.staged.lock().unwrap();
            panic!("contained panic while holding the staging mutex");
        })
        .join();
        assert!(panicked.is_err(), "the helper thread must have panicked");

        // Staging still admits, and the entry already staged is not lost.
        producer.stage_message_token(int(2), MsgToken::Undefined, false);
        inbox.ingest();
        assert_eq!(
            inbox.drain_messages().collect::<Vec<_>>(),
            vec![int(1), int(2)],
            "a poisoned staging mutex must not drop or reorder staged sends"
        );
    }

    fn msg_match(n: i64) -> impl Fn(&Term) -> bool {
        move |t: &Term| matches!(t.view(), ReprView::Int(v) if v == n)
    }

    fn any(_: &Term) -> bool {
        true
    }

    fn identity_domain() -> &'static dreamvm_term::VmIdentityDomain {
        use std::sync::OnceLock;
        static DOMAIN: OnceLock<dreamvm_term::VmIdentityDomain> = OnceLock::new();
        DOMAIN.get_or_init(dreamvm_term::VmIdentityDomain::new)
    }

    fn make_pid() -> Pid {
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        identity_domain()
            .classify_pid(SymPid::new(node, 1, 0, 0), None)
            .expect("valid local pid")
    }

    fn exit_sig(reason: ExitReason, link_exit: bool) -> Signal {
        Signal::Exit {
            from: make_pid(),
            reason,
            link_exit,
            normal_kills: false,
            trace_token: None,
            priority: false,
        }
    }

    // -- native selective receive: `take_matching` (v0.8 A5) ----------------

    fn ref_n(n: u32) -> Ref {
        let node = "nonode@nohost".parse::<Atom>().expect("atom");
        identity_domain()
            .classify_ref(erly_symbols::Ref::new(node, 0, &[n]).expect("ref"), None)
            .expect("valid local ref")
    }

    fn atom(s: &str) -> Term {
        Term::atom(s.parse::<Atom>().expect("atom"))
    }

    /// `{Ref, Reply}` -- the gen_call reply shape (ref at element 0).
    fn reply_tuple(r: &Ref, v: i64) -> Term {
        Term::tuple(vec![Term::reference(r.clone()), int(v)])
    }

    /// `{'DOWN', Ref, process, Obj, Info}` -- a monitor DOWN (ref at element 1).
    fn down_tuple(r: &Ref) -> Term {
        Term::tuple(vec![
            atom("DOWN"),
            Term::reference(r.clone()),
            atom("process"),
            int(0),
            atom("noproc"),
        ])
    }

    /// `{timeout, Ref, Msg}` -- a `start_timer` timeout (ref at element 1).
    fn timeout_tuple(r: &Ref, v: i64) -> Term {
        Term::tuple(vec![atom("timeout"), Term::reference(r.clone()), int(v)])
    }

    fn matched(m: TakeMatching) -> Term {
        match m {
            TakeMatching::Matched { term, .. } => term,
            TakeMatching::NoMatch { .. } => panic!("expected a match, got NoMatch"),
        }
    }

    #[test]
    fn take_matching_matches_reply_shape_at_element_zero() {
        let mut ib = Inbox::new();
        let r = ref_n(7);
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(reply_tuple(&r, 42), MsgToken::Undefined);
        let got = matched(ib.take_matching(std::slice::from_ref(&r), 0));
        assert_eq!(got, reply_tuple(&r, 42));
        // The unrelated leading message is left in place.
        assert_eq!(ib.message_len(), 1);
        assert!(ib.peek_all().contains(&int(1)));
    }

    #[test]
    fn exit_predicates_are_signal_gated_and_never_fabricate_an_exit() {
        // The three exit predicates run on the per-receive readiness hot path
        // and short-circuit on `signal_count == 0` so a busy `receive` loop
        // with a large mailbox does not re-scan the message-dominated deque on
        // every check. This locks the two halves of that gate's correctness.
        //
        // Half 1: a large signal-free message backlog never reports a pending
        // exit, for either `trap_exit`.
        let mut ib = Inbox::new();
        for n in 0..1_000 {
            ib.push_message(int(n), MsgToken::Undefined);
        }
        assert_eq!(ib.signal_len(), 0);
        for trap in [false, true] {
            assert!(!ib.pending_fatal_exit(trap));
            assert!(!ib.has_pending_observable_exit(trap));
            assert!(!ib.has_pending_trap_interrupt_exit(trap));
        }

        // Half 2: the gate must not hide a real exit sitting behind that
        // backlog -- once a signal is queued, `signal_count > 0` and the scan
        // runs and observes it.
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(1)), true));
        assert!(ib.pending_fatal_exit(false));
        assert!(ib.has_pending_observable_exit(false));
        assert!(ib.has_pending_trap_interrupt_exit(false));
    }

    #[test]
    fn take_matching_matches_down_and_timeout_shapes_at_element_one() {
        let r = ref_n(3);
        for msg in [down_tuple(&r), timeout_tuple(&r, 9)] {
            let mut ib = Inbox::new();
            ib.push_message(msg.clone(), MsgToken::Undefined);
            let got = matched(ib.take_matching(std::slice::from_ref(&r), 0));
            assert_eq!(got, msg);
            assert!(ib.message_is_empty());
        }
    }

    #[test]
    fn take_matching_ref_equality_only_wrapped_non_watched_ref_does_not_match() {
        // An `erlang:start_timer` message `{timeout, Ref, Msg}` for a NON-watched
        // ref must NOT match -- ref-EQUALITY at the fixed position only.
        let mut ib = Inbox::new();
        let watched = ref_n(1);
        let other = ref_n(2);
        ib.push_message(timeout_tuple(&other, 5), MsgToken::Undefined);
        match ib.take_matching(std::slice::from_ref(&watched), 0) {
            TakeMatching::NoMatch { new_watermark } => assert_eq!(new_watermark, 1),
            TakeMatching::Matched { term, .. } => {
                panic!("a non-watched ref matched: {term:?}")
            }
        }
        assert_eq!(ib.message_len(), 1, "the non-matching message stays queued");
    }

    #[test]
    fn take_matching_does_not_reset_save_ptr() {
        // A plain selective receive in progress (save_ptr advanced past two
        // rejected leading messages) must keep its position across an await that
        // removes a message BELOW it: `remove_entry` shift-adjusts the pointer by
        // one, never resets it to 0 (unlike `try_receive`, which resets on a hit).
        let mut ib = Inbox::new();
        let r = ref_n(4);
        ib.push_message(reply_tuple(&r, 2), MsgToken::Undefined); // index 0
        ib.push_message(int(100), MsgToken::Undefined); // index 1
        ib.push_message(int(200), MsgToken::Undefined); // index 2
        // A selective receive scanned past the first two messages (now at 2).
        ib.advance_save(); // 0 -> 1
        ib.advance_save(); // 1 -> 2
        assert_eq!(ib.save_ptr(), 2);
        // The await removes the reply at index 0 (strictly below save_ptr).
        let got = matched(ib.take_matching(std::slice::from_ref(&r), 0));
        assert_eq!(got, reply_tuple(&r, 2));
        // save_ptr shifted DOWN by one (still addressing `int(200)`), NOT reset.
        assert_eq!(
            ib.save_ptr(),
            1,
            "save_ptr shift-adjusted by one, not reset to 0"
        );
    }

    #[test]
    fn take_matching_watermark_skips_the_consumed_prefix_and_removals_bump() {
        let mut ib = Inbox::new();
        let r = ref_n(8);
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        // First scan from 0: no match, watermark advances to the end (2).
        let removals0 = ib.removals();
        let wm = match ib.take_matching(std::slice::from_ref(&r), 0) {
            TakeMatching::NoMatch { new_watermark } => new_watermark,
            TakeMatching::Matched { .. } => panic!("unexpected match"),
        };
        assert_eq!(wm, 2);
        assert_eq!(ib.removals(), removals0, "no removal on a miss");
        // A matching reply arrives at the tail; scanning from the watermark finds
        // it without re-visiting the consumed prefix.
        ib.push_message(reply_tuple(&r, 7), MsgToken::Undefined); // index 2
        let got = matched(ib.take_matching(std::slice::from_ref(&r), wm));
        assert_eq!(got, reply_tuple(&r, 7));
        assert_eq!(ib.removals(), removals0 + 1, "a match bumps removals");
    }

    // -- message FIFO + selective receive (parity with Mailbox) -------------

    #[test]
    fn messages_consume_in_fifo_order() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        ib.push_message(int(3), MsgToken::Undefined);
        assert_eq!(ib.message_len(), 3);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(1)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(2)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(3)));
        assert_eq!(ib.try_receive(any), RecvResult::NoMatch);
        assert!(ib.message_is_empty());
    }

    #[test]
    fn selective_receive_skips_non_matching() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        ib.push_message(int(3), MsgToken::Undefined);
        assert_eq!(ib.try_receive(msg_match(2)), RecvResult::Consumed(int(2)));
        assert_eq!(ib.message_len(), 2);
        // 1 and 3 remain, in order.
        let rest: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(rest, vec![int(1), int(3)]);
    }

    #[test]
    fn save_ptr_advances_on_miss_and_resets_on_consume() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        assert_eq!(ib.try_receive(|_| false), RecvResult::NoMatch);
        assert_eq!(ib.save_ptr(), 2, "miss parks save_ptr at the tail");
        ib.push_message(int(3), MsgToken::Undefined);
        assert_eq!(ib.try_receive(msg_match(3)), RecvResult::Consumed(int(3)));
        assert_eq!(ib.save_ptr(), 0, "consume resets save_ptr");
    }

    #[test]
    fn loop_rec_peek_advance_consume_cycle() {
        let mut ib = Inbox::new();
        ib.push_message(int(10), MsgToken::Undefined);
        ib.push_message(int(20), MsgToken::Undefined);
        // peek head, reject, advance.
        assert_eq!(ib.peek_current(), Some(&int(10)));
        ib.advance_save();
        assert_eq!(ib.peek_current(), Some(&int(20)));
        // consume the second message, returns its (absent) token as the
        // `am_undefined` / PRESERVE state.
        assert_eq!(ib.consume_current_message(), Some(MsgToken::Undefined));
        assert_eq!(ib.message_len(), 1);
        assert_eq!(ib.peek_current(), Some(&int(10)));
    }

    #[test]
    fn consume_current_returns_token() {
        let mut ib = Inbox::new();
        let tok = Box::new(SeqTraceToken {
            label: int(42),
            ..SeqTraceToken::default()
        });
        ib.push_message(int(1), MsgToken::Token(tok));
        let got = ib.consume_current_message().expect("a message");
        let got = got.into_installable().expect("a token");
        assert_eq!(got.label, int(42));
    }

    // -- EEP-76 priority messages -------------------------------------------

    #[test]
    fn priority_messages_form_a_fifo_prefix_ahead_of_ordinary() {
        // Interleave ordinary + priority; drain order is all priority (FIFO)
        // then all ordinary (FIFO) -- the OTP `insert_prio_msg` semantics.
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined); // n1
        ib.push_priority_message(int(101), MsgToken::Undefined); // p1
        ib.push_message(int(2), MsgToken::Undefined); // n2
        ib.push_priority_message(int(102), MsgToken::Undefined); // p2
        assert_eq!(ib.prio_count(), 2);
        assert_eq!(ib.message_len(), 4);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(101)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(102)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(1)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(2)));
        assert_eq!(ib.prio_count(), 0, "consuming the prefix drains prio_count");
    }

    #[test]
    fn priority_insert_resets_a_parked_save_pointer() {
        // A selective receive rejects every ordinary message and parks the save
        // pointer at the tail. A priority message then inserted at the FRONT must
        // pull the save pointer back so the SAME suspended receive can match it --
        // OTP's `FS_SET_SAVE_INFO_FIRST` ("must set the save pointer otherwise we
        // might miss to match out this prio message").
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        // Receive looking only for `42`: misses, parks save_ptr at the tail.
        assert_eq!(ib.try_receive(msg_match(42)), RecvResult::NoMatch);
        assert_eq!(ib.save_ptr(), 2, "miss parks save_ptr past both messages");
        // A priority `42` lands at the front; the save pointer must reset to it.
        ib.push_priority_message(int(42), MsgToken::Undefined);
        assert_eq!(
            ib.save_ptr(),
            0,
            "priority insert before the parked ptr resets it"
        );
        assert_eq!(
            ib.try_receive(msg_match(42)),
            RecvResult::Consumed(int(42)),
            "the parked selective receive now matches the new priority message"
        );
    }

    #[test]
    fn signals_stay_behind_the_priority_prefix() {
        // A signal that arrives before any priority message ends up BEHIND the
        // priority prefix once a priority message is inserted (OTP: a converted
        // signal is an ordinary message, placed after the priority prefix). The
        // signal drain must still find it, and the prefix must be signal-free.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Normal, true)); // arrives first
        ib.push_priority_message(int(7), MsgToken::Undefined); // jumps ahead
        assert_eq!(ib.prio_count(), 1);
        assert_eq!(
            ib.entry_kinds(),
            vec!['m', 's'],
            "priority msg ahead of the signal"
        );
        assert!(ib.next_signal().is_some(), "the signal is still drainable");
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(7)));
    }

    // -- signals: drain order, high-prio preempt ----------------------------

    #[test]
    fn signals_drain_high_prio_then_arrival_order() {
        let mut ib = Inbox::new();
        // arrival: normal-exit signal, then a message, then a direct kill.
        ib.push_signal(exit_sig(ExitReason::Normal, false));
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Kill, false)); // direct kill -> high prio
        assert_eq!(ib.signal_len(), 2);
        // kill drains first (preempt), then the normal-exit signal.
        assert!(matches!(
            ib.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(matches!(
            ib.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Normal,
                ..
            })
        ));
        assert!(ib.next_signal().is_none());
        // the message survives the signal drain, untouched.
        assert_eq!(ib.message_len(), 1);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(1)));
    }

    #[test]
    fn next_signal_removes_from_middle_preserving_message_order() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Normal, true)); // link-prop, not high prio
        ib.push_message(int(2), MsgToken::Undefined);
        // drain the single signal; messages 1,2 keep order.
        assert!(ib.next_signal().is_some());
        assert!(ib.next_signal().is_none());
        let rest: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(rest, vec![int(1), int(2)]);
    }

    #[test]
    fn try_receive_skips_a_pending_signal_entry() {
        // A native process may scan messages with a signal still queued.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        ib.push_message(int(7), MsgToken::Undefined);
        // The matcher must never see the signal; it matches the message.
        assert_eq!(ib.try_receive(msg_match(7)), RecvResult::Consumed(int(7)));
        // The signal is still queued (try_receive does not drain signals).
        assert_eq!(ib.signal_len(), 1);
    }

    #[test]
    fn save_ptr_survives_signal_drain_between_receives() {
        // Regression for the dropped-DOWN/dropped-EXIT-message conformance
        // break: a receive scan that misses while a SIGNAL is queued parks the
        // save pointer at the physical end (which counts the signal entry).
        // Draining that signal shrinks the deque; if the save pointer is not
        // pulled back with it, the next-arriving message lands at an index the
        // stale pointer skips and the receive never sees it.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(1)), true));
        assert_eq!(ib.try_receive(any), RecvResult::NoMatch);
        assert_eq!(
            ib.save_ptr(),
            1,
            "miss parks save_ptr past the signal entry"
        );
        // Drain the signal (the interp / harness does this between receives).
        assert!(ib.next_signal().is_some());
        assert_eq!(
            ib.save_ptr(),
            0,
            "draining a signal before the save pointer pulls it back"
        );
        // The converted message now arrives; it MUST be found.
        ib.push_message(int(42), MsgToken::Undefined);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(42)));
    }

    #[test]
    fn save_ptr_tracks_message_across_interleaved_signal_drain() {
        // A message is already queued and rejected (save pointer parked past
        // it); a signal queued behind it is then drained. The save pointer must
        // shift to still sit AFTER the rejected message, so a later message is
        // found while the rejected one stays correctly unscanned.
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        assert_eq!(ib.try_receive(msg_match(99)), RecvResult::NoMatch);
        assert_eq!(ib.save_ptr(), 2, "scanned msg(1) + skipped signal -> ptr=2");
        assert!(ib.next_signal().is_some());
        assert_eq!(
            ib.save_ptr(),
            1,
            "signal removed before ptr -> ptr decremented"
        );
        ib.push_message(int(2), MsgToken::Undefined);
        assert_eq!(ib.try_receive(msg_match(2)), RecvResult::Consumed(int(2)));
    }

    #[test]
    fn pending_fatal_exit_matches_signalqueue_table() {
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(1)), true));
        assert!(ib.pending_fatal_exit(false));
        assert!(!ib.pending_fatal_exit(true));
    }

    #[test]
    fn trapped_link_exit_waits_for_io_but_direct_exit_interrupts() {
        let mut linked = Inbox::new();
        linked.push_signal(exit_sig(ExitReason::Normal, true));
        assert!(linked.has_pending_observable_exit(true));
        assert!(
            !linked.has_pending_trap_interrupt_exit(true),
            "a trapped linked EXIT stays ordered behind the in-flight I/O"
        );

        let mut direct = Inbox::new();
        direct.push_signal(exit_sig(ExitReason::Abnormal(int(1)), false));
        assert!(
            direct.has_pending_trap_interrupt_exit(true),
            "a direct exit/2 keeps DREAM's prompt-shutdown interrupt"
        );

        let mut fatal_link = Inbox::new();
        fatal_link.push_signal(exit_sig(ExitReason::Abnormal(int(1)), true));
        assert!(
            fatal_link.has_pending_trap_interrupt_exit(false),
            "a linked exit that is fatal still interrupts the trap"
        );
    }

    #[test]
    fn flush_down_signal_removes_matching_ref() {
        let r = ref_n(7);
        let mut ib = Inbox::new();
        ib.push_signal(Signal::Down {
            ref_id: r.clone(),
            object: crate::MonitorObject::Pid(make_pid()),
            reason: Term::nil(),
        });
        assert_eq!(ib.signal_len(), 1);
        ib.flush_down_signal(&r);
        assert_eq!(ib.signal_len(), 0);
    }

    // -- signal_count mirror: cached O(1) len must track the O(n) scan --------

    #[test]
    fn signal_count_mirrors_scan_across_every_mutation() {
        // Drives all four removal paths (next_signal via the arrival deque,
        // next_signal/pop_high_prio_signal via the high-priority queue,
        // take_next_queued_signal, flush_down_signal) plus the message-only
        // sweep (which must NOT touch the signal count), asserting the cached
        // `signal_count` equals the ground-truth scan at every step.
        let down_ref = ref_n(7);
        let mut ib = Inbox::new();
        let check = |ib: &Inbox, expect: usize| {
            assert_eq!(ib.signal_len(), ib.scan_signal_len());
            assert_eq!(ib.signal_len(), expect);
            assert_eq!(ib.signal_is_empty(), expect == 0);
        };
        check(&ib, 0);

        // Interleave messages, normal (FIFO) signals, a direct kill
        // (high-priority queue), and a Down.
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(9)), true)); // normal, in deque
        check(&ib, 1);
        ib.push_message(int(2), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Kill, false)); // high-priority
        check(&ib, 2);
        ib.push_signal(Signal::Down {
            ref_id: down_ref.clone(),
            object: crate::MonitorObject::Pid(make_pid()),
            reason: Term::nil(),
        });
        check(&ib, 3);

        // A message-only sweep removes messages but keeps every signal.
        let removed = ib.sweep(|t| match t.view() {
            ReprView::Int(1) => SweepAction::<Pid>::Remove,
            _ => SweepAction::Keep,
        });
        assert_eq!(removed.len(), 1);
        check(&ib, 3);

        // flush_down_signal drops the Down.
        ib.flush_down_signal(&down_ref);
        check(&ib, 2);

        // pop_high_prio_signal drains the kill; a second call is a no-op.
        assert!(ib.pop_high_prio_signal().is_some());
        check(&ib, 1);
        assert!(ib.pop_high_prio_signal().is_none());
        check(&ib, 1);

        // take_next_queued_signal + discard drains the remaining deque signal.
        let (i, _sig) = ib.take_next_queued_signal().expect("the queued signal");
        check(&ib, 0);
        ib.discard_signal_slot(i);
        check(&ib, 0);

        // next_signal on an empty inbox stays at zero.
        assert!(ib.next_signal().is_none());
        check(&ib, 0);
    }

    #[test]
    fn gc_root_capacity_hint_tracks_residency_tokens_and_removal() {
        let mut ib = Inbox::new();
        let token = SeqTraceToken {
            label: Term::tuple(vec![int(7), int(8)]),
            ..SeqTraceToken::default()
        };

        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Token(Box::new(token.clone())));
        ib.push_message_with_residency(int(3), MsgToken::Token(Box::new(token)), true);
        assert_eq!(
            ib.gc_root_capacity_hint(),
            3,
            "two on-heap messages plus one on-heap token label are roots; the off-heap entry is not"
        );

        ib.clear_message_tokens();
        assert_eq!(ib.gc_root_capacity_hint(), 2);

        assert_eq!(
            ib.try_receive(|term| term.as_int() == Some(1)),
            RecvResult::Consumed(int(1))
        );
        assert_eq!(ib.gc_root_capacity_hint(), 1);

        assert!(ib.flush_first_matching_message(|term| term.as_int() == Some(2)));
        assert_eq!(ib.gc_root_capacity_hint(), 0);

        let mut visited = 0usize;
        let _authority = ib.visit_roots_mut(|_, _| visited += 1);
        assert_eq!(
            visited, 0,
            "the remaining off-heap message exposes no roots"
        );
    }

    // -- arrival order is preserved by construction (chunk-1 substrate) -----

    #[test]
    fn push_message_and_push_signal_share_arrival_order() {
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(9)), true));
        ib.push_message(int(100), MsgToken::Undefined);
        // The signal entry precedes the message entry in the deque: chunk 2
        // will exploit this to fold in-place. Here we just assert the signal is
        // physically ahead by draining it and confirming the message remains.
        assert!(matches!(ib.next_signal(), Some(Signal::Exit { .. })));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(100)));
    }

    // -- chunk 2: in-place signal->message fold -----------------------------

    #[test]
    fn take_then_convert_folds_message_at_signal_arrival_slot() {
        // Arrival order: msg(1), signal, msg(2). Draining the signal and
        // converting it to msg(99) must place 99 at the signal's OWN slot ->
        // [1, 99, 2], not the tail. This is the chunk-2 in-place fold (OTP
        // `convert_to_msg`'s `*next_sig = msg`).
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(7)), true));
        ib.push_message(int(2), MsgToken::Undefined);
        let (i, sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1, "signal sits at its arrival slot");
        assert!(matches!(sig, Signal::Exit { .. }));
        ib.convert_signal_in_place(i, int(99), MsgToken::Undefined);
        assert_eq!(ib.message_len(), 3);
        let order: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(
            order,
            vec![int(1), int(99), int(2)],
            "converted message keeps the signal's arrival position, not the tail"
        );
    }

    #[test]
    fn convert_behind_a_parked_save_pointer_stays_scannable() {
        // An in-place signal->message fold whose
        // slot the suspended selective `receive` has ALREADY parked past must pull
        // the save pointer back to the converted message, exactly as an EEP-76
        // priority insert does (`priority_insert_resets_a_parked_save_pointer`).
        //
        // Sequence (the "reduction-boundary drain while parked at a receive"
        // shape): a signal sits between two non-matching messages; a miss-scan
        // parks the save pointer at the tail, PAST the signal's slot; then the
        // signal drains and converts to the awaited reply -- landing at its
        // arrival slot, which is now strictly behind the save pointer.
        //
        // Pre-fix the reply was orphaned (scan floor sat past it -> Suspend, the
        // gen_server:call reply surfacing later in handle_info). This is a
        // constructed-input invariant test: the current interp always drains
        // signals BEFORE it scans (`op_loop_rec`/`op_wait` call `drain_signals`
        // first), so ingest-at-tail keeps a live-flow conversion at index
        // >= save_ptr and this exact ordering is not reached today
        // (`convert_in_place_via_live_ingest_flow_stays_at_or_after_save_ptr`
        // guards that). The fold itself must nonetheless honour the save-pointer
        // floor for every caller, present and future -- the sibling
        // `push_priority_message` already does.
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(7)), true));
        ib.push_message(int(2), MsgToken::Undefined);

        // The suspended receive scanned both messages, matched neither, and
        // parked the pointer at the deque end -- past the signal at index 1.
        assert_eq!(ib.try_receive(msg_match(42)), RecvResult::NoMatch);
        assert_eq!(
            ib.save_ptr(),
            3,
            "miss parks save_ptr at the tail, past the signal"
        );

        // Drain the signal and fold it to the awaited reply (int(42)) at its
        // arrival slot (index 1) -- now strictly behind the parked pointer.
        let (i, _sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1);
        ib.convert_signal_in_place(i, int(42), MsgToken::Undefined);
        assert_eq!(
            ib.save_ptr(),
            1,
            "the fold pulls the save pointer back to the converted reply (FS_SET_SAVE_INFO_FIRST)"
        );

        // The re-scan finds the reply -- not orphaned behind the pointer.
        assert_eq!(
            ib.try_receive(msg_match(42)),
            RecvResult::Consumed(int(42)),
            "the converted reply is scannable; pre-fix it was skipped (Suspend)"
        );
    }

    #[test]
    fn convert_many_keeps_passive_adjacent_and_invalidates_both_scan_floors() {
        // Active-N HTTP completion replaces one signal with DATA then PASSIVE.
        // The extra physical entry must neither strand either message behind a
        // selective-receive save pointer nor leave a native-await watermark
        // believing its old physical indexes are still stable.
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(Signal::DeferredMessage { id: 7 });
        ib.push_message(int(2), MsgToken::Undefined);

        assert_eq!(ib.try_receive(msg_match(99)), RecvResult::NoMatch);
        assert_eq!(ib.save_ptr(), 3);
        let removals = ib.removals();
        let (index, signal) = ib.take_next_queued_signal().expect("deferred signal");
        assert!(matches!(signal, Signal::DeferredMessage { id: 7 }));
        assert_eq!(ib.removals(), removals);

        ib.convert_signal_in_place_many(index, vec![int(100), int(101)], false);
        assert_eq!(ib.removals(), removals + 1);
        assert_eq!(
            ib.save_ptr(),
            index,
            "DATA is visible to the parked receive"
        );
        assert_eq!(
            ib.try_receive(msg_match(101)),
            RecvResult::Consumed(int(101)),
            "the adjacent PASSIVE notification is visible too"
        );
        // `MailboxAwaitState` snapshots this counter and restarts from zero
        // when it changes, so the old watermark cannot skip either insertion.
        assert_ne!(ib.removals(), removals);
        assert_eq!(
            ib.drain_messages().collect::<Vec<_>>(),
            vec![int(1), int(100), int(2)],
            "DATA stays at the placeholder and PASSIVE immediately followed it"
        );
    }

    #[test]
    fn convert_in_place_via_live_ingest_flow_stays_at_or_after_save_ptr() {
        // In the live interpreter flow, every scan point
        // (`op_loop_rec`/`op_wait`) drains signals
        // BEFORE it peeks, and `ingest` folds a cross-scheduler arrival at the TAIL
        // (an ordinary message via `push_message`, a signal via `push_signal`;
        // a priority message folds to the front but self-corrects the pointer).
        // So a signal is always converted at an index >= the parked save pointer
        // and lands at or after the scan floor -- visible without any pull-back.
        //
        // This models that live ordering: a selective receive parks (no signals
        // present), THEN the reply is staged into the producer and ingested (tail),
        // THEN drained + converted. The converted reply sits at save_ptr and is
        // found -- byte-identical whether or not the defensive fold correction
        // fires (it does not, index == save_ptr).
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        // Suspended receive: both messages rejected, pointer parked at the tail.
        assert_eq!(ib.try_receive(msg_match(42)), RecvResult::NoMatch);
        assert_eq!(
            ib.save_ptr(),
            2,
            "parked past the two messages, no signal present"
        );

        // Cross-scheduler reply staged, then ingested at the tail (as the Wake /
        // install re-ingest does) -- a signal at index 2 == save_ptr.
        let p = ib.producer();
        p.stage_signal(exit_sig(ExitReason::Abnormal(int(42)), true));
        ib.ingest();

        // Drain converts it in place at index 2 (>= save_ptr): visible, no pull-back.
        let (i, _sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(
            i, 2,
            "ingest appended the signal at the tail, at the save pointer"
        );
        ib.convert_signal_in_place(i, int(42), MsgToken::Undefined);
        assert_eq!(
            ib.save_ptr(),
            2,
            "index == save_ptr: no correction, still at the floor"
        );
        assert_eq!(
            ib.try_receive(msg_match(42)),
            RecvResult::Consumed(int(42)),
            "the live ingest+drain flow keeps the reply at/after the scan floor",
        );
    }

    #[test]
    fn take_then_discard_settles_save_ptr_like_remove() {
        // A rejected message parks the save pointer past it AND a skipped signal
        // (ptr = 2). Taking + discarding the signal must pull the pointer back
        // to 1 so a later message is still found -- parity with the
        // `next_signal` / `remove_entry` path the non-converting drain replaces.
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        assert_eq!(ib.try_receive(msg_match(99)), RecvResult::NoMatch);
        assert_eq!(ib.save_ptr(), 2, "scanned msg(1) + skipped signal -> ptr=2");
        let (i, _sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1);
        ib.discard_signal_slot(i);
        assert_eq!(
            ib.save_ptr(),
            1,
            "discarding a signal before the pointer pulls it back"
        );
        ib.push_message(int(2), MsgToken::Undefined);
        assert_eq!(ib.try_receive(msg_match(2)), RecvResult::Consumed(int(2)));
    }

    #[test]
    fn high_prio_kill_drains_before_queued_signals_without_index() {
        // A direct kill preempts: it drains first via `pop_high_prio_signal`,
        // carrying no deque slot, while a normal-priority signal waits in the
        // arrival-ordered deque for `take_next_queued_signal`.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Normal, true)); // queued (link prop)
        ib.push_signal(exit_sig(ExitReason::Kill, false)); // direct kill -> high prio
        assert!(matches!(
            ib.pop_high_prio_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(ib.pop_high_prio_signal().is_none());
        let (i, sig) = ib.take_next_queued_signal().expect("the queued signal");
        assert_eq!(i, 0);
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Normal,
                ..
            }
        ));
    }

    // -- sweep folds tokens away (no lockstep) ------------------------------

    #[test]
    fn sweep_removes_messages_and_keeps_signals_in_place() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        ib.push_message(int(2), MsgToken::Undefined);
        ib.push_message(int(3), MsgToken::Undefined);
        // Remove even messages.
        let removed: Vec<SweepRemoval<u32>> = ib.sweep(|t| match t.view() {
            ReprView::Int(n) if n % 2 == 0 => SweepAction::Remove,
            _ => SweepAction::Keep,
        });
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].term, int(2));
        assert_eq!(ib.message_len(), 2);
        assert_eq!(ib.signal_len(), 1, "signal kept in place");
    }

    #[test]
    fn sweep_recomputes_the_signal_scan_floor() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        ib.push_message(int(2), MsgToken::Undefined);
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(9)), true));

        // Advance the scan floor past the first signal by converting it to a
        // message. The remaining signal is now after a three-message prefix.
        let (index, signal) = ib.take_next_queued_signal().expect("first signal");
        assert!(matches!(
            signal,
            Signal::Exit {
                reason: ExitReason::Normal,
                ..
            }
        ));
        ib.convert_signal_in_place(index, int(100), MsgToken::Undefined);

        // Removing two messages below the old physical floor shifts the
        // remaining signal left. A stale floor would skip it (and trip the
        // scanner's debug invariant before searching).
        let removed: Vec<SweepRemoval<()>> = ib.sweep(|term| match term.view() {
            ReprView::Int(1) | ReprView::Int(100) => SweepAction::Remove,
            _ => SweepAction::Keep,
        });
        assert_eq!(
            removed.iter().map(|r| r.term.clone()).collect::<Vec<_>>(),
            vec![int(1), int(100)]
        );

        let (index, signal) = ib
            .take_next_queued_signal()
            .expect("signal shifted by the sweep remains visible");
        assert_eq!(index, 1);
        assert!(matches!(
            signal,
            Signal::Exit {
                reason: ExitReason::Abnormal(_),
                ..
            }
        ));
    }

    #[test]
    fn flush_first_matching_message_removes_only_first() {
        let mut ib = Inbox::new();
        ib.push_message(int(5), MsgToken::Undefined);
        ib.push_message(int(5), MsgToken::Undefined);
        assert!(ib.flush_first_matching_message(msg_match(5)));
        assert_eq!(ib.message_len(), 1);
        assert!(ib.flush_first_matching_message(msg_match(5)));
        assert!(!ib.flush_first_matching_message(msg_match(5)));
    }

    // -- producer / ingest: the ADR-0022 outer/inner delivery split ---------

    #[test]
    fn fresh_inbox_allocates_producer_on_first_request() {
        let mut ib = Inbox::new();
        assert!(
            ib.producer.get().is_none(),
            "fresh +S1-style inboxes do not need producer storage"
        );
        assert!(
            ib.take_staged().is_empty(),
            "no producer means no staged entries can exist"
        );
        ib.ingest();
        assert!(
            ib.producer.get().is_none(),
            "empty ingest must not materialise a producer"
        );

        let producer = ib.producer();
        assert!(
            ib.producer.get().is_some(),
            "requesting the producer materialises the stable Arc handle"
        );
        producer.stage_message(int(1), None);
        ib.ingest();
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(1)));
    }

    #[test]
    fn pending_lengths_include_cross_scheduler_staging() {
        let mut ib = Inbox::new();
        let producer = ib.producer();

        producer.stage_message(int(1), None);
        producer.stage_signal(exit_sig(ExitReason::Normal, false));

        assert_eq!(
            ib.message_len(),
            0,
            "staged work is not BEAM mailbox data yet"
        );
        assert_eq!(
            ib.signal_len(),
            0,
            "staged work is not in the inner signal queue yet"
        );
        assert_eq!(ib.pending_message_len(), 1);
        assert_eq!(ib.pending_signal_len(), 1);

        ib.ingest();
        assert_eq!(ib.pending_message_len(), 1, "folding must not double count");
        assert_eq!(ib.pending_signal_len(), 1, "folding must not double count");
    }

    #[test]
    fn ingest_folds_staged_messages_in_arrival_order() {
        // Staging via the producer end + ingest is behaviourally identical to
        // direct push_message: the staged FIFO order is the deque order.
        let mut ib = Inbox::new();
        let p = ib.producer();
        p.stage_message(int(1), None);
        p.stage_message(int(2), None);
        p.stage_message(int(3), None);
        // Nothing is visible until the consumer ingests.
        assert_eq!(
            ib.message_len(),
            0,
            "staged entries are invisible pre-ingest"
        );
        ib.ingest();
        assert_eq!(ib.message_len(), 3);
        let order: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(order, vec![int(1), int(2), int(3)]);
    }

    #[test]
    fn ingest_empty_is_a_noop() {
        let mut ib = Inbox::new();
        ib.push_message(int(7), MsgToken::Undefined);
        ib.ingest(); // nothing staged
        assert_eq!(ib.message_len(), 1);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(7)));
    }

    #[test]
    fn ingest_preserves_signal_message_arrival_order_for_the_fold() {
        // Stage msg(1), a signal, msg(2) through the producer. After ingest the
        // inner deque must be [msg(1), signal, msg(2)] so the chunk-2 in-place
        // fold (take + convert) lands the converted message at the signal's
        // arrival slot -> [1, 99, 2], not the tail. This proves ingest feeds the
        // FIFO-sensitive fold core exactly as direct pushes would.
        let mut ib = Inbox::new();
        let p = ib.producer();
        p.stage_message(int(1), None);
        p.stage_signal(exit_sig(ExitReason::Abnormal(int(7)), true));
        p.stage_message(int(2), None);
        ib.ingest();
        let (i, sig) = ib.take_next_queued_signal().expect("the staged signal");
        assert_eq!(i, 1, "signal folded in at its arrival slot");
        assert!(matches!(sig, Signal::Exit { .. }));
        ib.convert_signal_in_place(i, int(99), MsgToken::Undefined);
        let order: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(order, vec![int(1), int(99), int(2)]);
    }

    #[test]
    fn ingest_routes_high_prio_kill_to_the_preempt_queue() {
        // A direct kill staged through the producer must still land in the
        // high-priority queue at ingest, preempting any normal-priority signal.
        let mut ib = Inbox::new();
        let p = ib.producer();
        p.stage_signal(exit_sig(ExitReason::Normal, true)); // link-prop -> deque
        p.stage_signal(exit_sig(ExitReason::Kill, false)); // direct kill -> high prio
        ib.ingest();
        assert!(matches!(
            ib.pop_high_prio_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(ib.pop_high_prio_signal().is_none());
        // The normal-priority signal waits in the arrival-ordered deque.
        let (_i, sig) = ib.take_next_queued_signal().expect("the queued signal");
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Normal,
                ..
            }
        ));
    }

    #[test]
    fn ingest_after_parked_save_ptr_finds_the_new_message() {
        // The m_buf invariant under ingest: a receive miss parks save_ptr at the
        // tail; a message staged + ingested AFTER that lands beyond the park
        // point and must be found on the next scan (and the already-rejected
        // ones stay unscanned). Appending at the tail never disturbs save_ptr.
        let mut ib = Inbox::new();
        ib.push_message(int(1), MsgToken::Undefined);
        ib.push_message(int(2), MsgToken::Undefined);
        assert_eq!(ib.try_receive(|_| false), RecvResult::NoMatch);
        assert_eq!(ib.save_ptr(), 2, "miss parks save_ptr at the tail");
        // A new message arrives cross-scheduler (staged) and is ingested.
        ib.producer().stage_message(int(3), None);
        ib.ingest();
        assert_eq!(ib.save_ptr(), 2, "ingest's tail-append leaves save_ptr put");
        assert_eq!(ib.try_receive(msg_match(3)), RecvResult::Consumed(int(3)));
        assert_eq!(ib.save_ptr(), 0, "consume resets save_ptr");
        // 1 and 2 are still queued, in order, never wrongly skipped.
        let rest: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(rest, vec![int(1), int(2)]);
    }

    #[test]
    fn producer_handle_delivers_across_threads() {
        // The producer is Send + Sync: a sender on another OS thread stages into
        // the same buffer the owning "scheduler" thread later ingests. This is
        // the cross-scheduler delivery the ADR-0022 split exists for.
        let mut ib = Inbox::new();
        let p = ib.producer();
        let handles: Vec<_> = (0..4)
            .map(|n| {
                let p = Arc::clone(&p);
                std::thread::spawn(move || p.stage_message(int(n), None))
            })
            .collect();
        for h in handles {
            h.join().expect("staging thread panicked");
        }
        ib.ingest();
        assert_eq!(ib.message_len(), 4, "all four cross-thread sends delivered");
        // The set is intact (order among concurrent producers is lock-order,
        // which the test does not pin -- only that nothing is lost or duplicated).
        let mut got: Vec<i64> = ib
            .drain_messages()
            .map(|t| match t.view() {
                ReprView::Int(v) => v,
                _ => panic!("non-int message"),
            })
            .collect();
        got.sort_unstable();
        assert_eq!(got, vec![0, 1, 2, 3]);
    }

    #[test]
    fn producer_close_waits_for_admitted_nif_send_commit_and_rejects_late_reserve() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let reservation = producer.reserve_nif_send().expect("live admission");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let closer = {
            let producer = Arc::clone(&producer);
            std::thread::spawn(move || {
                entered_tx.send(()).unwrap();
                producer.close_admission();
                closed_tx.send(()).unwrap();
            })
        };

        entered_rx.recv().unwrap();
        while !producer.closed.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        assert!(
            closed_rx.try_recv().is_err(),
            "close must wait for the reservation"
        );
        assert!(
            producer.reserve_nif_send().is_none(),
            "admission closes before the earlier reservation commits"
        );

        // The admitted send emits its ordinary process trace before publishing
        // the reserved payload. If target exit closes admission in that gap,
        // only this reservation's trace may bypass closure. An unrelated stale
        // producer message in the same window must still be rejected.
        reservation.stage_trace(&int(6));
        producer.stage_message(int(8), None);
        reservation.commit(&int(7), MsgToken::Undefined, false);
        closed_rx.recv().unwrap();
        closer.join().unwrap();
        inbox.ingest();
        assert_eq!(inbox.peek_all(), vec![int(6), int(7)]);
    }

    #[test]
    fn producer_close_waits_for_dropped_nif_send_reservation() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let reservation = producer.reserve_nif_send().expect("live admission");
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let closer = {
            let producer = Arc::clone(&producer);
            std::thread::spawn(move || {
                producer.close_admission();
                closed_tx.send(()).unwrap();
            })
        };

        while !producer.closed.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        assert!(closed_rx.try_recv().is_err());
        drop(reservation);
        closed_rx.recv().unwrap();
        closer.join().unwrap();
        assert_eq!(producer.message_len(), 0);
    }

    #[test]
    fn prepared_exit_closes_before_waiting_for_an_admitted_nif_send() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let reservation = producer.reserve_nif_send().expect("live admission");
        let committer = {
            let producer = Arc::clone(&producer);
            std::thread::spawn(move || {
                while !producer.closed.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                assert!(
                    producer.reserve_nif_send().is_none(),
                    "a new reservation cannot prolong an exit already waiting"
                );
                reservation.stage_trace(&int(1));
                reservation.commit(&int(2), MsgToken::Undefined, false);
            })
        };

        let (staged, _) = inbox
            .prepare_exit_and_close()
            .expect("exit buffers reserve");
        committer.join().expect("reservation commit thread");
        assert_eq!(staged.len(), 2, "both preaccepted NIF entries survive");
        assert_eq!(producer.message_len(), 0);
        assert!(producer.reserve_nif_send().is_none());
    }

    #[test]
    fn nif_send_reservation_can_publish_only_one_trace_entry() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let reservation = producer.reserve_nif_send().expect("live admission");
        reservation.stage_trace(&int(1));
        let duplicate = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reservation.stage_trace(&int(2));
        }));
        assert!(duplicate.is_err());
        reservation.commit(&int(3), MsgToken::Undefined, false);
        inbox.ingest();
        assert_eq!(inbox.peek_all(), vec![int(1), int(3)]);
    }

    #[test]
    fn pristine_exit_reserve_failure_does_not_install_a_closed_producer() {
        let mut inbox = Inbox::new();
        inbox.signal_count = usize::MAX;
        assert!(inbox.prepare_exit_and_close().is_err());
        assert!(
            inbox.producer.get().is_none(),
            "a failed preflight leaves lazy admission unpublished"
        );

        inbox.signal_count = 0;
        let producer = inbox.producer();
        assert!(producer.try_stage_message_token(int(1), MsgToken::Undefined, false,));
        inbox.ingest();
        assert_eq!(inbox.peek_all(), vec![int(1)]);
    }

    #[test]
    fn exit_signal_capacity_combines_inner_and_staged_cohorts() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let pid = make_pid();
        inbox.push_signal(Signal::Link { from: pid.clone() });
        inbox.push_signal(Signal::SystemTask {
            request_id: int(1),
            requester: pid.clone(),
            kind: SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Major,
            },
        });
        producer.stage_signal(Signal::Link { from: pid.clone() });
        producer.stage_signal(Signal::SystemTask {
            request_id: int(2),
            requester: pid,
            kind: SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Minor,
            },
        });

        let (staged, mut prepared) = inbox
            .prepare_exit_and_close()
            .expect("the combined signal bound reserves once");
        for entry in staged {
            inbox.fold_entry(entry);
        }
        prepared.capture(&inbox);
        let (relationships, system_tasks) = prepared.into_parts();
        assert_eq!(relationships.len(), 2);
        assert_eq!(system_tasks.len(), 2);
    }

    #[test]
    fn exit_signal_capacity_overflow_is_typed_before_closure() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        producer.stage_signal(Signal::Link { from: make_pid() });
        inbox.signal_count = usize::MAX;
        assert!(matches!(
            inbox.prepare_exit_and_close(),
            Err(PrepareExitError::CapacityOverflow)
        ));
        assert!(!producer.closed.load(Ordering::Acquire));
        assert!(producer.try_stage_signal(Signal::Link { from: make_pid() }));
    }

    #[test]
    fn closure_before_publication_installs_an_inert_shared_producer() {
        let mut first = Inbox::new();
        let mut second = Inbox::new();
        first.close_admission();
        second.close_admission();

        let first_producer = first.producer();
        let second_producer = second.producer();
        assert!(Arc::ptr_eq(&first_producer, &second_producer));
        assert!(first_producer.reserve_nif_send().is_none());

        first_producer.stage_message(int(1), None);
        first_producer.stage_signal(exit_sig(ExitReason::Normal, false));
        first.ingest();
        second.ingest();
        assert_eq!(first.pending_message_len(), 0);
        assert_eq!(first.pending_signal_len(), 0);
        assert_eq!(second.pending_message_len(), 0);
        assert_eq!(second.pending_signal_len(), 0);
    }

    #[test]
    fn nif_send_reservation_keeps_trace_shaped_message_before_payload() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let reservation = producer.reserve_nif_send().expect("live admission");

        producer.stage_message(int(1), None);
        reservation.commit(&int(2), MsgToken::Undefined, false);
        inbox.ingest();

        assert_eq!(
            inbox.peek_all(),
            vec![int(1), int(2)],
            "trace publication precedes the reserved payload"
        );
    }

    /// `signal_floor` must stay a valid lower bound (no Signal below it) across
    /// EVERY mutation path, and scanning from the floor must yield exactly what
    /// scanning from zero would -- interleaves pushes, in-place conversions,
    /// selective receives, message flushes, sweeps, and signal takes. (The floor's
    /// debug_assert oracle also runs inside every scanner call here.)
    #[test]
    fn signal_floor_stays_a_valid_lower_bound_across_every_mutation() {
        let mut inbox = Inbox::new();
        let msg = |n: i64| Term::from(n);
        let sig = || exit_sig(ExitReason::Normal, true);
        // interleave: msg, sig, msg, sig, sig, msg
        inbox.push_message(msg(1), MsgToken::Undefined);
        inbox.push_signal(sig());
        inbox.push_message(msg(2), MsgToken::Undefined);
        inbox.push_signal(sig());
        inbox.push_signal(sig());
        inbox.push_message(msg(3), MsgToken::Undefined);

        // Take + convert the first signal in place (the hot delivery path):
        // the floor marches past the converted message.
        let (i, _s) = inbox.take_next_queued_signal().expect("first signal");
        inbox.convert_signal_in_place(i, msg(100), MsgToken::Undefined);

        // Selective receive removes a message BELOW the floor: the floor shifts
        // down and stays valid (the scanners' debug oracle checks on each call).
        let r = inbox.try_receive(|t| *t == msg(1));
        assert!(matches!(r, RecvResult::Consumed(_)));

        // Flush a message below the floor via the predicate path.
        inbox.push_message(msg(4), MsgToken::Undefined);
        assert!(inbox.flush_first_matching_message(|t| *t == msg(2)));

        // A sweep rebuilds the physical deque and therefore recomputes the
        // floor from the first surviving signal.
        let _: Vec<SweepRemoval<()>> = inbox.sweep(|_| SweepAction::Keep);

        // Take the remaining two signals; each scan starts at the floor and
        // must still find them in arrival order.
        let (i2, _s2) = inbox.take_next_queued_signal().expect("second signal");
        inbox.convert_signal_in_place(i2, msg(101), MsgToken::Undefined);
        let (_i3, _s3) = inbox.take_next_queued_signal().expect("third signal");
        assert!(inbox.take_next_queued_signal().is_none(), "deque drained");

        // next_signal path: a fresh signal after the long converted prefix.
        inbox.push_signal(sig());
        assert!(inbox.next_signal().is_some());
        assert!(inbox.next_signal().is_none());

        // Ground truth: converted + original messages all present, in order.
        let msgs: Vec<Term> = inbox.message_iter().cloned().collect();
        assert_eq!(msgs, vec![msg(100), msg(101), msg(3), msg(4)]);
    }

    #[test]
    fn closing_an_inbox_serializes_with_cross_scheduler_link_admission() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let node = erly_symbols::Atom::known("nonode@nohost");
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain
            .classify_pid(erly_symbols::Pid::new(node.clone(), 1, 0, 0), None)
            .expect("valid local pid");
        let late = domain
            .classify_pid(erly_symbols::Pid::new(node, 2, 0, 0), None)
            .expect("valid local pid");

        assert!(producer.stage_relationship_signal(Signal::Link {
            from: first.clone(),
        }));
        let staged = inbox.close_and_take_staged();
        let admitted = staged.into_iter().next().expect("one admitted link");
        let StagedEntry::Signal(signal) = admitted else {
            panic!("link admission must stage a signal")
        };
        assert!(
            matches!(signal.into_signal(), Signal::Link { from } if from == first),
            "closure returns the admitted link to exit cleanup"
        );
        assert!(
            !producer.stage_relationship_signal(Signal::Link { from: late }),
            "a link cannot enter an abandoned producer after closure"
        );
    }

    #[test]
    fn closed_inbox_rejects_a_late_monitor_relationship() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let _ = inbox.close_and_take_staged();
        let node = erly_symbols::Atom::known("nonode@nohost");
        let domain = dreamvm_term::VmIdentityDomain::new();
        let by = domain
            .classify_pid(erly_symbols::Pid::new(node.clone(), 1, 0, 0), None)
            .expect("valid local pid");
        let ref_id = domain
            .classify_ref(
                erly_symbols::Ref::new(node, 0, &[1]).expect("valid ref"),
                None,
            )
            .expect("valid local ref");

        assert!(
            !producer.stage_relationship_signal(Signal::Monitor {
                ref_id,
                by,
                registered_name: None,
            }),
            "a monitor cannot enter an abandoned producer after closure"
        );
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Inbox {
    pub(crate) fn prepare_selected_guarded_staged_publication<'drain, 'producer>(
        &mut self,
        placeholder: ExecutionWord,
        mut front: GuardedResidentStagedFront<'drain, 'producer>,
    ) -> ResidentStagedFrontPreparation<'drain, 'producer> {
        let entry = front
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match self.prepare_selected_staged_publication(placeholder, entry) {
            Ok(publication) => {
                ResidentStagedFrontPreparation::Prepared(GuardedResidentStagedPublication {
                    front: Some(front),
                    publication: Some(publication),
                })
            }
            Err(ResidentStagedPublicationPreparationFailure::Fatal(entry)) => {
                assert!(
                    front.entry.replace(entry).is_none(),
                    "one rooted preparation rejection restores exactly one source"
                );
                ResidentStagedFrontPreparation::Fatal(front)
            }
            Err(ResidentStagedPublicationPreparationFailure::Retry(entry)) => {
                assert!(
                    front.entry.replace(entry).is_none(),
                    "one rooted preparation retry restores exactly one source"
                );
                ResidentStagedFrontPreparation::Retry(front)
            }
        }
    }

    pub(crate) fn prepare_selected_rootless_staged_publication<'drain, 'producer>(
        &mut self,
        front: GuardedResidentStagedFront<'drain, 'producer>,
    ) -> ResidentRootlessStagedFrontPreparation<'drain, 'producer> {
        self.prepare_selected_rootless_staged_publication_with(front, |_| {})
    }

    fn prepare_selected_rootless_staged_publication_with<'drain, 'producer>(
        &mut self,
        mut front: GuardedResidentStagedFront<'drain, 'producer>,
        before_validate: impl FnOnce(&mut Self),
    ) -> ResidentRootlessStagedFrontPreparation<'drain, 'producer> {
        if !front.is_rootless_identity() {
            return ResidentRootlessStagedFrontPreparation::Rooted(front);
        }

        let Some(after_signal_count) = self.signal_count.checked_add(1) else {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(_) => return ResidentRootlessStagedFrontPreparation::Fatal(front),
        };
        if self.entries.try_reserve(1).is_err() {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        }
        let storage = PreparedSignalTarget::storage();
        let lane = ResidentSignalPublicationLane::Normal;
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(lane, after_signal_count) else {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        };
        let credit = ResidentSignalPublicationCredit {
            reservation: reservation.seal(snapshot),
            lane,
            after_signal_count,
            final_state,
        };
        before_validate(self);
        let credit_valid = credit.reservation.validate(
            self,
            credit.final_state,
            credit.reservation.rollback.and_then(|rollback| {
                rollback
                    .snapshot
                    .after_signal(credit.lane, credit.after_signal_count)
            }),
        );
        if credit_valid.is_err() {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        }

        let signal = front.take_rootless_identity_after_prevalidation();
        let publication = PrevalidatedResidentSignalPublication {
            credit,
            roots: None,
            target: PreparedSignalTarget::Zero { storage, signal },
            _thread_bound: std::marker::PhantomData,
        };
        ResidentRootlessStagedFrontPreparation::Prepared(GuardedResidentRootlessStagedPublication {
            front: Some(front),
            publication: Some(publication),
            #[cfg(test)]
            reject_postcommit: false,
        })
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod migration_tests {
    use super::*;

    fn owned_cohort(terms: Vec<OwnedTerm>) -> OwnedTermCohort {
        let mut storage =
            OwnedTermCohort::reserve_exact_storage(terms.len()).expect("fixture cohort storage");
        storage.extend(terms);
        OwnedTermCohort::from_preallocated(storage).expect("fixture roles share portable backing")
    }

    fn trace_metadata() -> ResidentSeqTraceMetadata {
        ResidentSeqTraceMetadata {
            serial_prev: 17,
            serial_curr: 18,
            sender: None,
            send: true,
            recv: false,
            print: false,
            timestamp: false,
            monotonic_timestamp: false,
            strict_monotonic_timestamp: false,
        }
    }

    fn link_signal(from: dreamvm_term::Pid) -> Signal {
        Signal::Link { from }
    }

    fn staged_identity_pid(entry: StagedEntry) -> dreamvm_term::Pid {
        let StagedEntry::Signal(signal) = entry else {
            panic!("the fixture stages only identity signals")
        };
        let ResidentStagedSignal::Identity(Signal::Link { from }) = signal.into_resident_signal()
        else {
            panic!("the fixture stages only link signals")
        };
        from
    }

    fn scalar_signal_recipe() -> ResidentSignalPublicationRecipe {
        let domain = dreamvm_term::VmIdentityDomain::new();
        ResidentSignalPublicationRecipe::normal_port_exit(
            domain.mint_port(1).expect("fixture port"),
        )
        .expect("a normal port exit has no resident roots")
    }

    fn system_task_reply_batch(
        id: &'static str,
        kind: &SystemTaskKind,
        result: bool,
    ) -> PreparedResidentSystemTaskReplyBatch {
        PreparedResidentSystemTaskReplyBatch::try_new(
            OwnedTerm::portable_atom(erly_symbols::Atom::known(id)),
            kind,
            result,
        )
        .unwrap_or_else(|_| panic!("the fixed reply carrier preallocates"))
    }

    fn system_task_reply_parts(entry: StagedEntry) -> (String, String, bool) {
        let StagedEntry::ResidentSystemTaskReply(recipe) = entry else {
            panic!("the fixture stages only system-task replies")
        };
        let (mut request_ids, _plan, tag, result) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(_) => panic!("the fixed reply plan prepares"),
        };
        let request_id = request_ids
            .pop()
            .expect("one reply retains one request identifier");
        let request_id = request_id
            .as_portable_atom()
            .expect("the fixture identifier is portable")
            .as_str()
            .to_owned();
        (tag.as_str().to_owned(), request_id, result)
    }

    fn exit_trace_batch(
        reason: &'static str,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> PreparedResidentExitTraceBatch {
        PreparedResidentExitTraceBatch::try_new(
            OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
            tracee,
            timestamp,
        )
        .unwrap_or_else(|_| panic!("the fixed trace carrier preallocates"))
    }

    fn exit_trace_parts(
        entry: StagedEntry,
    ) -> (
        String,
        dreamvm_term::Pid,
        dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        let StagedEntry::ResidentExitTrace(recipe) = entry else {
            panic!("the fixture stages only exit traces")
        };
        let (mut reasons, _plan, tracee, timestamp) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(_) => panic!("the fixed exit-trace plan prepares"),
        };
        let reason = reasons
            .pop()
            .expect("one exit trace retains one reason")
            .as_portable_atom()
            .expect("the fixture reason is portable")
            .as_str()
            .to_owned();
        (reason, tracee, timestamp)
    }

    #[test]
    fn prepared_system_task_replies_preserve_exact_shape_and_fifo() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let gc = SystemTaskKind::GarbageCollect {
            mode: crate::GcRequest::Major,
        };
        let code = SystemTaskKind::CheckProcessCode {
            module: dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("reply_fixture"), 0, 0),
        };
        producer
            .begin_prepared_system_task_reply_commit(system_task_reply_batch(
                "first_request",
                &gc,
                false,
            ))
            .expect("the open producer admits the first reply")
            .commit();
        producer
            .begin_prepared_system_task_reply_commit(system_task_reply_batch(
                "second_request",
                &code,
                true,
            ))
            .expect("the open producer admits the second reply")
            .commit();

        let observed: Vec<_> = inbox
            .take_staged()
            .into_iter()
            .map(system_task_reply_parts)
            .collect();
        assert_eq!(
            observed,
            vec![
                (
                    "garbage_collect".to_owned(),
                    "first_request".to_owned(),
                    false,
                ),
                (
                    "check_process_code".to_owned(),
                    "second_request".to_owned(),
                    true,
                ),
            ]
        );
    }

    #[test]
    fn prepared_exit_traces_preserve_reason_timestamp_and_fifo() {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(31, 0).expect("fixture tracee");
        let second = domain.mint_pid(32, 0).expect("fixture tracee");
        producer
            .begin_prepared_exit_trace_commit(exit_trace_batch(
                "first_reason",
                first.clone(),
                TraceTimestampSnapshot::None,
            ))
            .expect("the open producer admits the first trace")
            .commit();
        producer
            .begin_prepared_exit_trace_commit(exit_trace_batch(
                "second_reason",
                second.clone(),
                TraceTimestampSnapshot::StrictMonotonic {
                    time: 41,
                    unique: 42,
                },
            ))
            .expect("the open producer admits the second trace")
            .commit();

        let observed: Vec<_> = inbox
            .take_staged()
            .into_iter()
            .map(exit_trace_parts)
            .collect();
        assert_eq!(
            observed,
            vec![
                (
                    "first_reason".to_owned(),
                    first,
                    TraceTimestampSnapshot::None,
                ),
                (
                    "second_reason".to_owned(),
                    second,
                    TraceTimestampSnapshot::StrictMonotonic {
                        time: 41,
                        unique: 42,
                    },
                ),
            ]
        );
    }

    #[test]
    fn selected_exit_trace_builds_the_exact_timestamped_mailbox_message() {
        use core::convert::Infallible;
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (_term_owner, lease) = runtime_owner
            .claim_term_domain_owner()
            .expect("the fixture claims one term domain");
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease)
            .expect("the matching lease builds one process heap");
        let tracee = domain.mint_pid(34, 0).expect("fixture tracee");
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        producer
            .begin_prepared_exit_trace_commit(exit_trace_batch(
                "trace_reason",
                tracee.clone(),
                TraceTimestampSnapshot::Now {
                    mega_seconds: 1,
                    seconds: 2,
                    microseconds: 3,
                },
            ))
            .expect("the open producer admits the trace")
            .commit();

        let placeholder = heap.with_term_scope(|scope| scope.nil());
        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one trace is staged");
        let ResidentStagedFrontPreparation::Prepared(mut guarded) =
            inbox.prepare_selected_guarded_staged_publication(placeholder, front)
        else {
            panic!("the fresh destination prevalidates the trace")
        };
        let PrevalidatedResidentStagedPublication::ExitTrace(publication) =
            guarded.take_publication()
        else {
            panic!("the staged trace prepares one destination-built publication")
        };
        let atoms = dreamvm_atom_table::AtomTable::default();
        let postcommit = heap.with_term_scope(|mut scope| {
            publication
                .install_for_scheduler_terminal(&mut scope, &lease, &atoms, |_admission| {
                    Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0))
                })
                .expect("the empty destination inventory installs the trace")
        });
        guarded.commit();
        drop(drain);
        assert!(
            !inbox
                .prepare_scheduler_resident_inbox_postcommit(postcommit)
                .publish()
        );

        let mut message = None;
        let roots = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                assert!(message.replace(*word).is_none());
            }
        });
        roots.retain();
        let message = message.expect("the exit trace publishes one mailbox message");
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(message, |event| {
                    assert_eq!(event.tuple_arity().unwrap(), Some(5));
                    event
                        .with_tuple_element(0, |tag| {
                            assert_eq!(tag.as_atom().unwrap().unwrap().as_str(), "trace_ts");
                        })
                        .unwrap()
                        .unwrap();
                    event
                        .with_tuple_element(1, |observed| {
                            assert_eq!(
                                observed.with_pid(Clone::clone).unwrap(),
                                Some(tracee.clone())
                            );
                        })
                        .unwrap()
                        .unwrap();
                    event
                        .with_tuple_element(2, |kind| {
                            assert_eq!(kind.as_atom().unwrap().unwrap().as_str(), "exit");
                        })
                        .unwrap()
                        .unwrap();
                    event
                        .with_tuple_element(3, |reason| {
                            assert_eq!(reason.as_atom().unwrap().unwrap().as_str(), "trace_reason");
                        })
                        .unwrap()
                        .unwrap();
                    event
                        .with_tuple_element(4, |timestamp| {
                            assert_eq!(timestamp.tuple_arity().unwrap(), Some(3));
                            for (index, expected) in [1, 2, 3].into_iter().enumerate() {
                                timestamp
                                    .with_tuple_element(index, |value| {
                                        assert_eq!(value.as_small(), Some(expected));
                                    })
                                    .unwrap()
                                    .unwrap();
                            }
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap();
        });
    }

    #[test]
    fn exit_trace_busy_retry_restores_the_exact_fifo_front() {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let tracee = domain.mint_pid(33, 0).expect("fixture tracee");
        producer
            .begin_prepared_exit_trace_commit(exit_trace_batch(
                "retry_reason",
                tracee.clone(),
                TraceTimestampSnapshot::Monotonic(44),
            ))
            .expect("the open producer admits the trace")
            .commit();
        let held = inbox
            .publication_identity
            .reserve()
            .expect("hold the sole destination epoch");
        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one trace is staged");
        let ResidentStagedFrontPreparation::Retry(front) =
            inbox.prepare_selected_guarded_staged_publication(nil_word(), front)
        else {
            panic!("a busy destination is retryable")
        };
        drop(front);
        drop(drain);
        drop(held);

        assert_eq!(
            exit_trace_parts(
                inbox
                    .take_staged()
                    .into_iter()
                    .next()
                    .expect("retry restores the trace")
            ),
            (
                "retry_reason".to_owned(),
                tracee,
                TraceTimestampSnapshot::Monotonic(44),
            )
        );
    }

    #[test]
    fn system_task_reply_busy_retry_restores_the_exact_fifo_front() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let gc = SystemTaskKind::GarbageCollect {
            mode: crate::GcRequest::Major,
        };
        producer
            .begin_prepared_system_task_reply_commit(system_task_reply_batch(
                "retry_request",
                &gc,
                false,
            ))
            .expect("the open producer admits the reply")
            .commit();
        producer
            .begin_prepared_system_task_reply_commit(system_task_reply_batch(
                "later_request",
                &gc,
                false,
            ))
            .expect("the open producer admits the suffix")
            .commit();
        let held = inbox
            .publication_identity
            .reserve()
            .expect("hold the sole destination epoch");
        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one reply is staged");
        let ResidentStagedFrontPreparation::Retry(front) =
            inbox.prepare_selected_guarded_staged_publication(nil_word(), front)
        else {
            panic!("a busy destination is retryable")
        };
        drop(front);
        drop(drain);
        drop(held);

        let observed: Vec<_> = inbox
            .take_staged()
            .into_iter()
            .map(system_task_reply_parts)
            .collect();
        assert_eq!(
            observed,
            vec![
                (
                    "garbage_collect".to_owned(),
                    "retry_request".to_owned(),
                    false,
                ),
                (
                    "garbage_collect".to_owned(),
                    "later_request".to_owned(),
                    false,
                ),
            ]
        );
    }

    #[test]
    fn system_task_reply_epoch_exhaustion_is_permanent_and_restores_source() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let gc = SystemTaskKind::GarbageCollect {
            mode: crate::GcRequest::Major,
        };
        producer
            .begin_prepared_system_task_reply_commit(system_task_reply_batch(
                "fatal_request",
                &gc,
                false,
            ))
            .expect("the open producer admits the reply")
            .commit();
        inbox
            .publication_identity
            .brand
            .issued_epoch
            .store(u64::MAX, Ordering::Release);
        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one reply is staged");
        let ResidentStagedFrontPreparation::Fatal(front) =
            inbox.prepare_selected_guarded_staged_publication(nil_word(), front)
        else {
            panic!("an exhausted publication epoch is permanent")
        };
        drop(front);
        drop(drain);

        let [restored] = inbox
            .take_staged()
            .try_into()
            .unwrap_or_else(|_: Vec<StagedEntry>| panic!("one source is restored"));
        assert_eq!(
            system_task_reply_parts(restored),
            (
                "garbage_collect".to_owned(),
                "fatal_request".to_owned(),
                false,
            )
        );
    }

    #[test]
    fn selected_exit_system_task_census_and_commit_preserve_exact_fifo() {
        let mut inbox = Inbox::new();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let requester = domain.mint_pid(43, 0).expect("requester fixture pid");
        let linked = domain.mint_pid(44, 0).expect("relationship fixture pid");
        let proof = dreamvm_term::execution_word_proof();
        let first = proof.small(71).expect("first request identifier");
        let second = proof.small(72).expect("second request identifier");
        inbox.push_signal(Signal::SystemTask {
            request_id: crate::signal_queue::ResidentSignalRoot::unpublished(first),
            requester: requester.clone(),
            kind: SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Major,
            },
        });
        inbox.push_signal(Signal::Link {
            from: linked.clone(),
        });
        inbox.push_signal(Signal::SystemTask {
            request_id: crate::signal_queue::ResidentSignalRoot::unpublished(second),
            requester: requester.clone(),
            kind: SystemTaskKind::CheckProcessCode {
                module: dreamvm_term::AtomIndex::pack(
                    erly_symbols::Atom::known("exit_fixture"),
                    0,
                    0,
                ),
            },
        });

        let prepared = inbox
            .prepare_selected_exit_system_tasks()
            .expect("the exact queued census preallocates");
        assert_eq!(
            prepared
                .iter()
                .map(|task| task.request_id)
                .collect::<Vec<_>>(),
            vec![first, second]
        );
        assert!(prepared.iter().all(|task| task.requester == requester));
        inbox.commit_selected_exit_system_tasks(&prepared);

        let Some(Signal::Link { from }) = inbox.next_signal() else {
            panic!("system-task cleanup preserves unrelated signal order")
        };
        assert_eq!(from, linked);
        assert!(inbox.next_signal().is_none());
    }

    #[test]
    fn deferred_exit_replacement_preserves_the_frozen_trace_label() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(41, 0).expect("source fixture pid");
        let old_reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("old_reason"));
        let label = OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_label"));
        let mut recipe = ResidentSignalPublicationRecipe::abnormal_exit(
            source,
            owned_cohort(vec![old_reason, label]),
            Some(trace_metadata()),
            true,
            false,
            false,
        )
        .expect("a traced abnormal exit retains reason then label");

        recipe.replace_selected_owner_exit_reason(owned_cohort(vec![OwnedTerm::portable_atom(
            erly_symbols::Atom::known("replacement"),
        )]));
        let (roots, target) = recipe.into_prepared_signal();
        assert_eq!(target.root_count(), 2);
        let Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label }) = roots else {
            panic!("a replaced traced exit uses the mixed-backing purpose")
        };
        assert_eq!(
            reason.as_portable_atom().map(|atom| atom.as_str()),
            Some("replacement")
        );
        assert_eq!(
            label.as_portable_atom().map(|atom| atom.as_str()),
            Some("trace_label")
        );
    }

    #[test]
    fn scalar_traced_exit_becomes_abnormal_without_advancing_trace_state() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(42, 0).expect("source fixture pid");
        let metadata = trace_metadata();
        let mut recipe = ResidentSignalPublicationRecipe::normal_exit(
            source,
            Some(owned_cohort(vec![OwnedTerm::portable_atom(
                erly_symbols::Atom::known("trace_label"),
            )])),
            Some(metadata.clone()),
            true,
            false,
            false,
        )
        .expect("a scalar traced exit retains one label");

        recipe.replace_selected_owner_exit_reason(owned_cohort(vec![OwnedTerm::portable_atom(
            erly_symbols::Atom::known("replacement"),
        )]));
        let (_, target) = recipe.into_prepared_signal();
        let PreparedSignalTarget::Two {
            purpose:
                PreparedTwoRootSignal::ExitReasonAndTrace {
                    metadata: observed, ..
                },
            ..
        } = target
        else {
            panic!("a scalar traced replacement becomes an abnormal two-role exit")
        };
        assert_eq!(observed.serial_prev, metadata.serial_prev);
        assert_eq!(observed.serial_curr, metadata.serial_curr);
    }

    #[test]
    fn guarded_drain_restores_current_and_suffix_before_later_arrivals() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(1, 0).expect("first fixture pid");
        let second = domain.mint_pid(2, 0).expect("second fixture pid");
        let later = domain.mint_pid(3, 0).expect("later fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(first.clone())));
        assert!(producer.stage_relationship_signal(link_signal(second.clone())));

        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("the first entry is claimed");
        drop(front);
        drop(drain);
        assert!(producer.stage_relationship_signal(link_signal(later.clone())));

        let observed: Vec<_> = inbox
            .take_staged()
            .into_iter()
            .map(staged_identity_pid)
            .collect();
        assert_eq!(observed, vec![first, second, later]);
    }

    #[test]
    fn guarded_exit_seal_rejects_late_arrivals_and_retains_the_prefix() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(30, 0).expect("first fixture pid");
        let second = domain.mint_pid(31, 0).expect("second fixture pid");
        let late = domain.mint_pid(32, 0).expect("late fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(first.clone())));
        assert!(producer.stage_relationship_signal(link_signal(second.clone())));

        let mut drain = producer.begin_guarded_resident_drain();
        drain.seal_admission();
        let late_producer = Arc::clone(&producer);
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(0);
        let late_stage = std::thread::spawn(move || {
            started_tx
                .send(())
                .expect("the owner waits for the late stage attempt");
            late_producer.stage_relationship_signal(link_signal(late))
        });
        started_rx
            .recv()
            .expect("the late stager reaches producer admission");
        drop(drain);
        assert!(!late_stage.join().expect("the late stager remains defined"));

        let observed: Vec<_> = inbox
            .take_staged()
            .into_iter()
            .map(staged_identity_pid)
            .collect();
        assert_eq!(observed, vec![first, second]);
    }

    #[test]
    fn guarded_rooted_preparation_drop_restores_the_exact_front() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(33, 0).expect("source fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(source.clone())));

        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one staged relationship");
        match inbox.prepare_selected_guarded_staged_publication(
            dreamvm_term::execution_word_proof().nil(),
            front,
        ) {
            ResidentStagedFrontPreparation::Prepared(prepared) => drop(prepared),
            ResidentStagedFrontPreparation::Retry(_) => {
                panic!("the scalar fixture must not retry preparation")
            }
            ResidentStagedFrontPreparation::Fatal(_) => {
                panic!("one valid identity front prevalidates")
            }
        }
        drop(drain);

        let restored = inbox.take_staged();
        assert_eq!(restored.len(), 1);
        assert_eq!(
            staged_identity_pid(restored.into_iter().next().unwrap()),
            source
        );
    }

    #[test]
    fn selected_exit_relationship_cleanup_is_preflighted_and_exact() {
        let mut inbox = Inbox::new();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let linked = domain.mint_pid(34, 0).expect("link fixture pid");
        let leader = domain.mint_pid(35, 0).expect("leader fixture pid");
        inbox.push_signal(Signal::Link {
            from: linked.clone(),
        });
        inbox.push_signal(Signal::SetGroupLeader {
            new_leader: leader.clone(),
        });

        let prepared = inbox
            .prepare_selected_exit_relationships()
            .expect("one rootless cleanup preflights");
        assert_eq!(
            prepared,
            vec![SelectedQueuedExitRelationship::Link { from: linked }]
        );
        inbox.commit_selected_exit_relationships(&prepared);

        let remaining: Vec<_> = inbox.signal_iter().collect();
        assert_eq!(remaining.len(), 1);
        assert!(matches!(
            remaining[0],
            Signal::SetGroupLeader { new_leader } if new_leader == &leader
        ));
    }

    #[test]
    fn guarded_drain_drop_and_unwind_restore_every_unconsumed_entry() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(4, 0).expect("first fixture pid");
        let second = domain.mint_pid(5, 0).expect("second fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(first.clone())));
        assert!(producer.stage_relationship_signal(link_signal(second.clone())));

        let mut inbox = inbox;
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut drain = producer.begin_guarded_resident_drain();
            let front = drain.claim_front().expect("the first entry is claimed");
            let ResidentRootlessStagedFrontPreparation::Prepared(_publication) =
                inbox.prepare_selected_rootless_staged_publication(front)
            else {
                panic!("the identity source prevalidates")
            };
            panic!("exercise unwind after source transit")
        }));
        assert!(panic.is_err());
        let observed: Vec<_> = inbox
            .take_staged()
            .into_iter()
            .map(staged_identity_pid)
            .collect();
        assert_eq!(observed, vec![first, second]);
    }

    #[test]
    fn guarded_fatal_retirement_drops_the_exact_suffix() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(6, 0).expect("first fixture pid");
        let second = domain.mint_pid(7, 0).expect("second fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(first)));
        assert!(producer.stage_relationship_signal(link_signal(second)));

        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain
            .claim_front()
            .expect("the failed current entry is claimed");
        let retired = front.seal_admission_and_retire();
        drop(drain);
        assert_eq!(retired.len(), 2);
        assert!(producer.staged.try_lock().is_ok());
        drop(retired);
        assert!(inbox.take_staged().is_empty());
        assert!(!producer.has_staged());
        let late = domain.mint_pid(8, 0).expect("late fixture pid");
        assert!(!producer.stage_relationship_signal(link_signal(late)));
    }

    #[test]
    fn rootless_native_publication_reserves_validates_and_publishes_once() {
        let mut inbox = Inbox::new();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(20, 0).expect("fixture pid");
        let producer = inbox.producer();
        assert!(producer.stage_relationship_signal(link_signal(from.clone())));
        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one identity signal is staged");
        let ResidentRootlessStagedFrontPreparation::Prepared(prepared) =
            inbox.prepare_selected_rootless_staged_publication(front)
        else {
            panic!("an identity signal is the native rootless subset")
        };
        let Ok(retired) = prepared.publish_into(&mut inbox) else {
            panic!("the rootless publication commits")
        };
        assert!(!retired);
        drop(drain);
        let Some(Signal::Link { from: observed }) = inbox.next_signal() else {
            panic!("the exact rootless signal publishes once")
        };
        assert_eq!(observed, from);
        assert!(inbox.next_signal().is_none());
    }

    #[test]
    fn rootless_reservation_failure_keeps_the_guarded_source_intact() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(21, 0).expect("fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(from.clone())));
        let held = inbox
            .publication_identity
            .reserve()
            .expect("hold the sole publication epoch");

        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one identity source is staged");
        let ResidentRootlessStagedFrontPreparation::Fatal(front) =
            inbox.prepare_selected_rootless_staged_publication(front)
        else {
            panic!("the held epoch rejects a second reservation")
        };
        drop(front);
        drop(drain);
        drop(held);
        let [restored] = inbox
            .take_staged()
            .try_into()
            .unwrap_or_else(|_: Vec<StagedEntry>| panic!("one source is restored"));
        assert_eq!(staged_identity_pid(restored), from);
    }

    #[test]
    fn rootless_prevalidation_failure_keeps_the_guarded_source_intact() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(22, 0).expect("fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(from.clone())));

        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one identity source is staged");
        let ResidentRootlessStagedFrontPreparation::Fatal(front) = inbox
            .prepare_selected_rootless_staged_publication_with(front, |destination| {
                destination.removals = destination.removals.saturating_add(1);
            })
        else {
            panic!("a changed destination snapshot rejects prevalidation")
        };
        drop(front);
        drop(drain);
        let [restored] = inbox
            .take_staged()
            .try_into()
            .unwrap_or_else(|_: Vec<StagedEntry>| panic!("one source is restored"));
        assert_eq!(staged_identity_pid(restored), from);
    }

    #[test]
    fn rootless_postcommit_rejection_restores_the_transited_source() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(23, 0).expect("fixture pid");
        assert!(producer.stage_relationship_signal(link_signal(from.clone())));

        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one identity source is staged");
        let ResidentRootlessStagedFrontPreparation::Prepared(mut publication) =
            inbox.prepare_selected_rootless_staged_publication(front)
        else {
            panic!("the identity source prevalidates")
        };
        publication.force_postcommit_rejection_for_test();
        let Err(rejected) = publication.publish_into(&mut inbox) else {
            panic!("the corrupted postcommit shape is rejected")
        };
        drop(rejected);
        drop(drain);
        let [restored] = inbox
            .take_staged()
            .try_into()
            .unwrap_or_else(|_: Vec<StagedEntry>| panic!("one source is restored"));
        assert_eq!(staged_identity_pid(restored), from);
        assert!(inbox.next_signal().is_none());
    }

    #[test]
    fn selected_system_limit_exit_stays_scalar_until_exact_atom_materialization() {
        let mut inbox = Inbox::new();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(24, 0)
            .expect("fixture pid");
        let recipe = ResidentSignalPublicationRecipe::system_limit_exit(
            from.clone(),
            None,
            None,
            true,
            false,
            false,
        )
        .expect("system_limit carries no resident root");
        let prepared = inbox
            .prepare_resident_signal_publication(nil_word(), recipe)
            .expect("reserve one scalar exit");
        let PrevalidatedResidentSignalPublication {
            mut credit,
            roots,
            target,
            _thread_bound: _,
        } = inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect("the unchanged exit prevalidates");
        assert!(roots.is_none());
        let signal = target.install([nil_word(); 2]);
        credit.reservation.arm_postcommit();
        inbox
            .prepare_scheduler_resident_inbox_postcommit(
                SchedulerResidentInboxPostcommitPublication {
                    kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
                    retirement_incident: false,
                    _thread_bound: std::marker::PhantomData,
                },
            )
            .publish();

        let Some(Signal::Exit {
            from: observed,
            reason,
            ..
        }) = inbox.next_signal()
        else {
            panic!("the exact exit signal is published")
        };
        assert_eq!(observed, from);
        assert_eq!(
            reason
                .selected_scalar_atom()
                .expect("system_limit is scalar")
                .as_str(),
            "system_limit"
        );
    }

    #[test]
    fn native_rootless_preparation_restores_a_recipe_front() {
        let mut inbox = Inbox::new();
        let producer = inbox.producer();
        assert!(
            producer
                .stage_detached_signal(StagedSignal::from_resident_recipe(scalar_signal_recipe(),))
        );
        let mut drain = producer.begin_guarded_resident_drain();
        let front = drain.claim_front().expect("one recipe is staged");
        let ResidentRootlessStagedFrontPreparation::Rooted(front) =
            inbox.prepare_selected_rootless_staged_publication(front)
        else {
            panic!("a recipe remains ordered for a rooted holder")
        };
        drop(front);
        drop(drain);
        let [entry] = inbox
            .take_staged()
            .try_into()
            .unwrap_or_else(|_: Vec<StagedEntry>| panic!("one recipe is restored"));
        let StagedEntry::Signal(signal) = entry else {
            panic!("the restored front remains a signal")
        };
        assert!(matches!(
            signal.into_resident_signal(),
            ResidentStagedSignal::Recipe(_)
        ));
    }

    fn nil_word() -> ExecutionWord {
        dreamvm_term::execution_word_proof().nil()
    }

    fn scalar_postcommit(inbox: &mut Inbox) -> SchedulerResidentInboxPostcommitPublication {
        let prepared = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("reserve one scalar signal");
        let PrevalidatedResidentSignalPublication {
            mut credit,
            roots,
            target,
            _thread_bound: _,
        } = inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect("the exact unchanged inbox prevalidates");
        assert!(roots.is_none());
        assert_eq!(target.root_count(), 0);
        let signal = target.install([nil_word(); 2]);
        credit.reservation.arm_postcommit();
        SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
            retirement_incident: false,
            _thread_bound: std::marker::PhantomData,
        }
    }

    fn message_postcommit(
        inbox: &mut Inbox,
        value: i64,
        priority: bool,
    ) -> SchedulerResidentInboxPostcommitPublication {
        let reservation = inbox
            .publication_identity
            .reserve()
            .expect("reserve one message epoch");
        let destination = if priority {
            &mut inbox.priority_messages
        } else {
            &mut inbox.entries
        };
        destination
            .try_reserve(1)
            .expect("reserve the exact message lane");
        let snapshot = inbox.publication_snapshot();
        let mut reservation = reservation.seal(snapshot);
        reservation.arm_postcommit();
        let after_counts = inbox
            .message_counts
            .checked_add(1, 1)
            .expect("fixture count")
            .0;
        let final_state = snapshot
            .after_message(priority, after_counts)
            .expect("fixture final state");
        SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit: ResidentInboxPublicationCredit {
                    reservation,
                    after_counts,
                    final_state,
                },
                entry: InboxEntry::Message {
                    term: dreamvm_term::execution_word_proof()
                        .small(value)
                        .expect("fixture small"),
                    token: ResidentInboxMsgToken::Nil,
                },
                priority,
            },
            retirement_incident: false,
            _thread_bound: std::marker::PhantomData,
        }
    }

    #[test]
    fn empty_resident_inbox_has_no_hidden_root_or_staging_authority() {
        let mut inbox = Inbox::new();
        assert_eq!(inbox.resident_root_counts(), (0, 0));
        let mut signal_roles = Vec::new();
        inbox.resident_signal_root_counts(|role| signal_roles.push(role));
        assert!(signal_roles.is_empty());
        let mut roles = Vec::new();
        let authority = inbox.visit_roots_mut(|role, _slot| roles.push(role));
        authority.retain();
        assert!(roles.is_empty());
    }

    #[test]
    fn selected_priority_lane_is_fifo_and_precedes_ordinary_roots() {
        let mut inbox = Inbox::new();
        for (value, priority) in [(10, false), (1, true), (2, true), (20, false)] {
            let publication = message_postcommit(&mut inbox, value, priority);
            assert!(
                !inbox
                    .prepare_scheduler_resident_inbox_postcommit(publication)
                    .publish()
            );
        }

        let mut visited = Vec::new();
        inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                visited.push(*word);
            }
        });
        let proof = dreamvm_term::execution_word_proof();
        assert_eq!(
            visited,
            [1, 2, 10, 20].map(|value| proof.small(value).expect("fixture small"))
        );
        assert_eq!(inbox.priority_messages.len(), 2);
        assert_eq!(inbox.entries.len(), 2);
    }

    #[test]
    fn selected_priority_arrival_does_not_rewind_the_ordinary_save_cursor() {
        let mut inbox = Inbox::new();
        let ordinary = message_postcommit(&mut inbox, 10, false);
        inbox
            .prepare_scheduler_resident_inbox_postcommit(ordinary)
            .publish();
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();

        let priority = message_postcommit(&mut inbox, 1, true);
        inbox
            .prepare_scheduler_resident_inbox_postcommit(priority)
            .publish();
        assert_eq!(inbox.save_ptr, 1);
        assert_eq!(inbox.priority_save_ptr, 0);
        assert!(inbox.has_unscanned_message());
        inbox.advance_save();
        assert!(!inbox.has_unscanned_message());
    }

    #[test]
    fn migration_relationship_staging_carries_no_resident_or_detached_term() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(1, 0).expect("fixture pid");
        assert!(producer.stage_relationship_signal(Signal::Link { from }));
        let staged = inbox.take_staged();
        assert!(matches!(staged.as_slice(), [StagedEntry::Signal(_)]));
    }

    fn poll_liveness(wait: &mut dreamvm_resources::ProcessLivenessWait) -> std::task::Poll<bool> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
    }

    #[test]
    fn stable_producer_orders_relationship_before_liveness_reply() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("fixture pid");
        assert!(producer.stage_relationship_signal(Signal::Link { from: from.clone() }));
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        assert!(
            producer.stage_detached_signal(StagedSignal::from_identity_signal(
                Signal::ProcessLivenessReply {
                    fence: ack.into_reply_fence(),
                },
            ))
        );

        let mut staged = inbox.take_staged().into_iter();
        let Some(StagedEntry::Signal(link)) = staged.next() else {
            panic!("the relationship keeps the first producer position")
        };
        assert!(matches!(
            link.into_resident_signal(),
            ResidentStagedSignal::Identity(Signal::Link { from: actual }) if actual == from
        ));
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);

        let Some(StagedEntry::Signal(barrier)) = staged.next() else {
            panic!("the liveness reply keeps the second producer position")
        };
        let ResidentStagedSignal::Identity(Signal::ProcessLivenessReply { mut fence }) =
            barrier.into_resident_signal()
        else {
            panic!("the second producer entry is the rootless reply")
        };
        fence.mark_alive();
        fence.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
        assert!(staged.next().is_none());
    }

    #[test]
    fn resident_message_is_visible_before_a_later_liveness_reply() {
        let mut inbox = Inbox::new();
        let message = message_postcommit(&mut inbox, 7, false);
        assert!(
            !inbox
                .prepare_scheduler_resident_inbox_postcommit(message)
                .publish()
        );

        let producer = inbox.producer();
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        assert!(
            producer.stage_detached_signal(StagedSignal::from_identity_signal(
                Signal::ProcessLivenessReply {
                    fence: ack.into_reply_fence(),
                },
            ))
        );
        let [entry] = inbox
            .take_staged()
            .try_into()
            .unwrap_or_else(|_: Vec<StagedEntry>| panic!("one liveness barrier is staged"));
        let StagedEntry::Signal(barrier) = entry else {
            panic!("the sole staged entry is a signal")
        };
        let ResidentStagedSignal::Identity(Signal::ProcessLivenessReply { fence }) =
            barrier.into_resident_signal()
        else {
            panic!("the staged entry is the rootless barrier")
        };
        inbox.push_signal(Signal::ProcessLivenessReply { fence });

        assert_eq!(inbox.entry_kinds(), vec!['m', 's']);
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);
        let Some(Signal::ProcessLivenessReply { mut fence }) = inbox.next_signal() else {
            panic!("the signal drain reaches the reply after message visibility")
        };
        fence.mark_alive();
        fence.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
    }

    #[test]
    fn closed_producer_rejects_liveness_reply_without_stranding_waiter() {
        let inbox = Inbox::new();
        let producer = inbox.producer();
        drop(inbox.close_and_take_staged());
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        assert!(
            !producer.stage_detached_signal(StagedSignal::from_identity_signal(
                Signal::ProcessLivenessReply {
                    fence: ack.into_reply_fence(),
                },
            ))
        );
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(false));
    }

    #[test]
    fn pending_liveness_reply_is_owner_work() {
        let mut inbox = Inbox::new();
        let (ack, _wait) = dreamvm_resources::ProcessLivenessAck::channel();
        inbox.push_signal(Signal::ProcessLivenessReply {
            fence: ack.into_reply_fence(),
        });
        assert!(inbox.has_pending_process_liveness_barrier());
    }

    #[test]
    fn non_liveness_retirement_preserves_the_exact_staged_signal() {
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(7, 0)
            .expect("fixture pid");
        let entry =
            StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(Signal::Link {
                from: from.clone(),
            })));

        let entry = match entry.retire_selected_process_liveness_request() {
            Ok(_) => panic!("a relationship signal is not a liveness request"),
            Err(entry) => entry,
        };
        let StagedEntry::Signal(signal) = entry else {
            panic!("rejected retirement returns the original signal entry")
        };
        assert!(matches!(
            signal.into_resident_signal(),
            ResidentStagedSignal::Identity(Signal::Link { from: actual }) if actual == from
        ));
    }

    #[test]
    fn resident_publication_credit_rejects_foreign_and_changed_inboxes() {
        let mut first = Inbox::new();
        let second = Inbox::new();
        let prepared = first
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("the first inbox reserves one scalar signal");
        assert_eq!(
            second
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("a safe inbox identity rejects a foreign destination"),
            ResidentInboxPublicationCreditRejection::ForeignInbox
        );
        assert_eq!(
            first
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0,
            "foreign prevalidation drops and cancels only its original credit"
        );

        let prepared = first
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("the original inbox reserves a fresh epoch");
        first
            .publication_identity
            .brand
            .active_epoch
            .store(0, Ordering::Release);
        assert_eq!(
            first
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("a retired epoch is stale even for the same inbox"),
            ResidentInboxPublicationCreditRejection::StaleEpoch
        );

        let prepared = first
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("the original inbox may reserve again");
        first.removals = 1;
        assert_eq!(
            first
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("the complete structural snapshot detects mutation"),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
    }

    #[test]
    fn resident_publication_credit_rejects_an_inexact_final_state() {
        let mut inbox = Inbox::new();
        let mut prepared = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("reserve one scalar signal");
        prepared.credit.final_state.signal_count = prepared
            .credit
            .final_state
            .signal_count
            .checked_add(1)
            .expect("fixture signal count");
        assert_eq!(
            inbox
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("the final state must be the exact reserved transition"),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0,
            "rejected final state drops and cancels its reservation"
        );
    }

    #[test]
    fn candidate_drop_cancels_only_its_matching_nonwrapping_epoch() {
        let mut inbox = Inbox::new();
        let first = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("reserve the first epoch");
        let first_epoch = first.credit.reservation.epoch;
        drop(first);
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0
        );
        assert!(inbox.entries.is_empty());
        assert!(inbox.high_prio.is_empty());
        assert_eq!(inbox.message_counts.0, 0);
        assert_eq!(inbox.signal_count, 0);
        assert_eq!(
            (inbox.save_ptr, inbox.priority_save_ptr, inbox.signal_floor),
            (0, 0, 0)
        );

        let second = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("cancellation permits one later reservation");
        let second_epoch = second.credit.reservation.epoch;
        assert!(
            second_epoch > first_epoch,
            "cancelled epochs are never reused"
        );
        let stale = InboxPublicationReservation {
            brand: Arc::clone(&inbox.publication_identity.brand),
            epoch: first_epoch,
            rollback: None,
            cancel_on_drop: true,
        };
        drop(stale);
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            second_epoch.get(),
            "a stale Drop cannot cancel the newer reservation"
        );
        drop(second);

        inbox
            .publication_identity
            .brand
            .issued_epoch
            .store(u64::MAX, Ordering::Release);
        assert_eq!(
            inbox
                .publication_identity
                .reserve()
                .expect_err("epochs do not wrap"),
            ResidentInboxPublicationReservationRejection::EpochExhausted
        );
    }

    #[test]
    fn abandoning_a_postcommit_token_cannot_unwind_and_blocks_overtaking() {
        let mut inbox = Inbox::new();
        let committed = scalar_postcommit(&mut inbox);
        let abandoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(committed);
        }));
        assert!(
            abandoned.is_ok(),
            "postcommit abandonment cannot unwind after the heap commit"
        );
        assert!(matches!(
            inbox.prepare_resident_signal_publication(nil_word(), scalar_signal_recipe()),
            Err(ResidentSignalPublicationPreparationError::Reservation {
                rejection: ResidentInboxPublicationReservationRejection::Busy,
                ..
            })
        ));
    }

    #[test]
    fn postcommit_publication_finishes_before_reporting_its_incident() {
        let mut inbox = Inbox::new();
        let mut committed = scalar_postcommit(&mut inbox);
        committed.retirement_incident = true;
        assert!(
            inbox
                .prepare_scheduler_resident_inbox_postcommit(committed)
                .publish()
        );
        assert_eq!(inbox.signal_count, 1);
        assert_eq!(inbox.entries.len(), 1);
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0,
            "publication releases the epoch only after queue membership exists"
        );
    }
}
