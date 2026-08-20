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
//! Signal-carried terms and messages delivered with
//! `message_queue_data = off_heap` own heap-independent storage and are not
//! part of that root set.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use dreamvm_term::{Ref, ReprView, Term};

use dreamvm_mailbox::{RecvResult, SweepAction, SweepRemoval};

use crate::process::{MsgToken, SeqTraceToken};
use crate::signal_queue::{
    MonitorObject, Signal, SystemTaskKind, has_pending_observable_exit_over,
    has_pending_trap_interrupt_exit_over, is_high_priority, pending_fatal_exit_over,
};
use crate::signals::ExitReason;

/// The outcome of a native selective-receive scan ([`Inbox::take_matching`]).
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
pub enum InboxEntry {
    /// A plain message delivered by `send`, with its optional seq_trace token.
    ///
    /// The token is boxed (and `None` for almost every message) for the same
    /// fan-out reason the prior parallel `mailbox_tokens` queue boxed it: a
    /// `None` slot is a single null pointer.
    Message {
        /// The message term (arrival order; what `receive` scans).
        term: Term,
        /// The three-state seq_trace token attached at send time
        /// (`am_undefined` / `NIL` / tuple -- see [`MsgToken`]).
        token: MsgToken,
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
        off_heap: bool,
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal(Box<Signal>),
}

#[inline]
fn message_gc_root_count(token: &MsgToken, off_heap: bool) -> usize {
    if off_heap {
        0
    } else {
        1 + usize::from(matches!(token, MsgToken::Token(_)))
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
        let messages = self
            .message_len()
            .checked_add(messages)
            .expect("inbox message count overflowed");
        let gc_roots = self
            .gc_root_count()
            .checked_add(gc_roots)
            .expect("inbox GC root count overflowed");
        let messages = u64::try_from(messages).expect("inbox message count fits u64");
        let gc_roots = u64::try_from(gc_roots).expect("inbox GC root count fits u64");
        assert!(
            messages <= Self::MESSAGE_MASK,
            "inbox exceeded its supported message bound"
        );
        assert!(
            gc_roots <= Self::ROOT_MAX,
            "inbox exceeded its supported GC root bound"
        );
        self.0 = messages | (gc_roots << Self::ROOT_SHIFT);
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
}

/// Proof that one inbox traversal classified every attached-fragment slot.
///
/// Only [`Inbox::visit_roots_mut`] can mint this token. The visitor exhaustively
/// distinguishes on-heap message roots from off-heap message fragments and
/// detached signals before returning it, so the scheduler cannot claim the
/// attached-fragment category is empty without consulting the owning inbox.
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
/// message, by contrast, has not yet been folded into the deque, so it carries
/// its priority *intent* here; [`Inbox::ingest`] consumes the intent and routes
/// the entry to [`Inbox::push_priority_message`] vs [`Inbox::push_message`],
/// after which the positional prefix is authoritative again.
///
/// The overwhelming common case (`stage_message`, an ordinary cross-scheduler
/// send) sets `priority: false`; only an `erlang:send(PrioAlias, Msg,
/// [priority])` that resolves to a sibling scheduler stages `priority: true`.
pub enum StagedEntry {
    /// A staged message with its seq_trace token and EEP-76 priority intent.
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
    /// A staged control signal (folds verbatim, arrival-ordered).
    Signal(Box<StagedSignal>),
}

/// Allocation-complete buffers for the accepted relationship and system-task
/// signals which process exit must settle before retiring a resident.
#[doc(hidden)]
pub struct PreparedExitSignals {
    pub(crate) relationships: Vec<Signal>,
    pub(crate) system_tasks: Vec<Signal>,
}

/// Failure to reserve the exact accepted-signal exit snapshot.
#[derive(Debug)]
#[doc(hidden)]
pub enum PrepareExitError {
    /// The allocator rejected a representable capacity request.
    Allocation(std::collections::TryReserveError),
    /// The exact accepted-entry bound does not fit `usize`.
    CapacityOverflow,
}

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
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Message {
                term,
                token,
                priority,
            } => {
                let _: &dreamvm_term::OffHeapTerm = term;
                let _: &StagedMsgToken = token;
                let _: &bool = priority;
            }
            Self::Signal(signal) => {
                let _: *const Box<StagedSignal> = signal;
            }
        }
        let _: fn(&StagedMsgToken) = StagedMsgToken::assert_detached_root_contract;
        let _: fn(&StagedSignal) = StagedSignal::assert_detached_root_contract;
    }
}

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
#[derive(Debug)]
pub struct StagedMsgToken(StagedMsgTokenKind);

#[derive(Debug)]
enum StagedMsgTokenKind {
    Undefined,
    Nil,
    Token(Box<StagedSeqTraceToken>),
}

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

#[derive(Debug)]
enum StagedExitReason {
    Normal,
    Abnormal(dreamvm_term::OffHeapTerm),
    Kill,
}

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
enum StagedSystemTaskKind {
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

#[derive(Debug)]
enum StagedSignalKind {
    Exit {
        from: dreamvm_term::Pid,
        reason: StagedExitReason,
        link_exit: bool,
        normal_kills: bool,
        trace_token: Option<StagedSeqTraceToken>,
        priority: bool,
    },
    PortExit {
        from: dreamvm_term::Port,
        reason: StagedExitReason,
    },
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
    SystemTask {
        request_id: dreamvm_term::OffHeapTerm,
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMsg {
        alias: dreamvm_term::Ref,
        msg: dreamvm_term::OffHeapTerm,
        token: StagedMsgToken,
        priority: bool,
    },
    DeferredMessage {
        id: u64,
    },
}

impl StagedSignalKind {
    fn assert_detached_root_contract(&self) {
        match self {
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
            Self::PortExit { from, reason } => {
                let _: &dreamvm_term::Port = from;
                let _: &StagedExitReason = reason;
            }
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
            Self::SystemTask {
                request_id,
                requester,
                kind,
            } => {
                let _: &dreamvm_term::OffHeapTerm = request_id;
                let _: &dreamvm_term::Pid = requester;
                let _: &StagedSystemTaskKind = kind;
            }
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
            Self::DeferredMessage { id } => {
                let _: &u64 = id;
            }
        }
        let _: fn(&StagedExitReason) = StagedExitReason::assert_detached_root_contract;
        let _: fn(&StagedSeqTraceToken) = StagedSeqTraceToken::assert_detached_root_contract;
        let _: fn(&MonitorObject) = MonitorObject::assert_gc_field_contract;
        let _: fn(&StagedSystemTaskKind) = StagedSystemTaskKind::assert_detached_root_contract;
        let _: fn(&StagedMsgToken) = StagedMsgToken::assert_detached_root_contract;
    }
}

impl StagedSignal {
    fn assert_detached_root_contract(&self) {
        let Self(kind) = self;
        let _: &StagedSignalKind = kind;
        let _: fn(&StagedSignalKind) = StagedSignalKind::assert_detached_root_contract;
    }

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
/// buffer is `Send + Sync` because every staged term is represented by
/// [`dreamvm_term::OffHeapTerm`]; the consumer materializes raw process-local
/// terms only after taking ownership on its scheduler thread.
///
/// Producers MUST off-heap-detach any heap-carried term BEFORE staging it (the
/// same contract `ProcessTable`'s cross-sched send already honours), so the
/// staged entry is heap-independent of the sender's arena across the hop.
pub struct InboxProducer {
    /// Newly-arrived entries awaiting the consumer's next [`Inbox::ingest`], in
    /// producer-arrival (lock-acquisition) order.
    staged: Mutex<Vec<StagedEntry>>,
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
    nif_send_reservations: AtomicUsize,
    nif_send_reservations_drained: Condvar,
}

impl InboxProducer {
    /// Compile-time ownership contract for the cross-scheduler staging owner.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            staged,
            staged_len,
            staged_messages,
            staged_signals,
            closed,
            nif_send_reservations,
            nif_send_reservations_drained,
        } = self;
        let _: &Mutex<Vec<StagedEntry>> = staged;
        let _: &AtomicUsize = staged_len;
        let _: &AtomicUsize = staged_messages;
        let _: &AtomicUsize = staged_signals;
        let _: &AtomicBool = closed;
        let _: &AtomicUsize = nif_send_reservations;
        let _: &Condvar = nif_send_reservations_drained;
        let _: fn(&StagedEntry) = StagedEntry::assert_detached_root_contract;
    }

    /// A fresh, empty producer handle.
    fn new(closed: bool) -> Arc<Self> {
        Arc::new(Self {
            staged: Mutex::new(Vec::new()),
            staged_len: AtomicUsize::new(0),
            staged_messages: AtomicUsize::new(0),
            staged_signals: AtomicUsize::new(0),
            closed: AtomicBool::new(closed),
            nif_send_reservations: AtomicUsize::new(0),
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
    pub fn stage_message(&self, term: Term, token: Option<Box<SeqTraceToken>>) {
        self.stage_message_prio(term, token, false)
    }

    /// Stage a *priority* message (EEP-76) for the owning process: the
    /// cross-scheduler counterpart of [`Inbox::push_priority_message`]. Used when
    /// an `erlang:send(PrioAlias, Msg, [priority])` resolves to a target owned by
    /// a sibling scheduler; the priority intent is carried on the staged entry
    /// and honoured at [`Inbox::ingest`] fold time. Ordinary sends use
    /// [`Self::stage_message`].
    pub fn stage_priority_message(&self, term: Term, token: Option<Box<SeqTraceToken>>) {
        self.stage_message_prio(term, token, true)
    }

    /// Stage a message with an explicit EEP-76 priority intent. Arrival order
    /// among concurrent producers is the lock-acquisition order (the `Mutex`
    /// serialises them), which is the order [`Inbox::ingest`] folds them into the
    /// inner deque.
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
    pub fn stage_message_token(&self, term: Term, token: MsgToken, priority: bool) {
        let _ = self.try_stage_message_token(term, token, priority);
    }

    /// Stage a message and report whether owner exit admitted it.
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

    /// Stage a signal for the owning process. High-priority routing (a direct
    /// kill preempting) is applied by [`Inbox::ingest`] via [`Inbox::push_signal`]
    /// at fold time, so it is identical to a directly-pushed signal.
    pub fn stage_signal(&self, signal: Signal) {
        let _ = self.try_stage_signal(signal);
    }

    /// Stage a signal only while owner admission remains open.
    ///
    /// Delivery routes use the result to preserve one accepted stage to one
    /// exact wake. Callers that intentionally treat closure as a silent drop may
    /// continue to use [`Self::stage_signal`].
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
        guard.push(StagedEntry::Signal(Box::new(StagedSignal::detach(signal))));
        self.staged_signals.fetch_add(1, Ordering::Release);
        self.staged_len.store(guard.len(), Ordering::Release);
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
        self.staged_len.store(guard.len(), Ordering::Release);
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
        std::mem::take(&mut *guard)
    }

    /// Close new relationship and NIF-send admission.
    ///
    /// Any NIF send that reserved first is allowed to publish. Waiting uses a
    /// condition variable that releases `staged`, so trace routing back to this
    /// same inbox cannot deadlock.
    pub(crate) fn close_admission(&self) {
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        while self.nif_send_reservations.load(Ordering::Relaxed) != 0 {
            guard = self
                .nif_send_reservations_drained
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Close admission and take every entry admitted first.
    pub(crate) fn close_and_take_staged(&self) -> Vec<StagedEntry> {
        let mut guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        while self.nif_send_reservations.load(Ordering::Relaxed) != 0 {
            guard = self
                .nif_send_reservations_drained
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        self.staged_len.store(0, Ordering::Release);
        self.staged_messages.store(0, Ordering::Release);
        self.staged_signals.store(0, Ordering::Release);
        std::mem::take(&mut *guard)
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
pub(crate) struct NifSendReservation {
    producer: Arc<InboxProducer>,
    active: bool,
    trace_staged: AtomicBool,
}

impl NifSendReservation {
    /// Stage this admitted send's process-trace event before its payload.
    ///
    /// This is the reservation-specific closure bypass: target exit may close
    /// generic producer admission after this send won its reservation, but it
    /// waits for that reservation to publish both entries. No unrelated stale
    /// producer can use this door.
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
    /// Messages and non-high-priority signals in true arrival order.
    entries: VecDeque<InboxEntry>,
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
    prio_count: usize,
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
            entries: VecDeque::new(),
            high_prio: VecDeque::new(),
            save_ptr: 0,
            prio_count: 0,
            message_counts: InboxMessageCounts::default(),
            signal_count: 0,
            signal_floor: 0,
            removals: 0,
            producer: OnceLock::new(),
        }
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

    /// Reserve exact exit-signal buffers and close ingress under one producer
    /// lock acquisition.
    ///
    /// No sender can publish between the capacity snapshot and the close. The
    /// caller may therefore fold the returned staged batch and fill both
    /// buffers without any later allocation.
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
    pub fn push_priority_message(&mut self, term: Term, token: MsgToken) {
        self.push_priority_message_with_residency(term, token, false);
    }

    /// Residency-aware counterpart of [`Self::push_priority_message`] (see
    /// [`Self::push_message_with_residency`] for the `off_heap` marker's role):
    /// an EEP-76 priority message delivered to an `off_heap`-mode receiver is
    /// still stored in an off-heap fragment and excluded from the GC rootset.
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
    #[cfg(test)]
    pub(crate) fn prio_count(&self) -> usize {
        self.prio_count
    }

    /// Decrement the priority prefix if the entry removed at physical index `i`
    /// was inside it (a priority message consumed / flushed / swept). Signals
    /// live at `i >= prio_count`, so a signal drain leaves the prefix untouched.
    #[inline]
    fn shrink_prio_prefix_on_remove(&mut self, i: usize) {
        if i < self.prio_count {
            self.prio_count -= 1;
        }
    }

    /// Number of queued messages (excludes signals).
    pub fn message_len(&self) -> usize {
        self.message_counts.message_len()
    }

    /// Exact O(1) capacity needed for the inbox portion of a process GC root
    /// set. On-heap message terms and token labels count; detached signals and
    /// off-heap message fragments do not.
    pub fn gc_root_capacity_hint(&self) -> usize {
        self.message_counts.gc_root_count()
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
        self.entries.len()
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
        self.shrink_prio_prefix_on_remove(i);
        Some(token)
    }

    /// Remove the current candidate message, discarding its token.
    ///
    /// The token-agnostic shim for callers that never carry a seq_trace token.
    pub fn consume_current(&mut self) {
        let _ = self.consume_current_message();
    }

    /// Reset the save pointer to the head of the queue (post-timeout rescan).
    pub fn reset_save(&mut self) {
        self.save_ptr = 0;
    }

    /// Borrowing iterator over the queued message terms in arrival order
    /// (signals skipped). Non-consuming; does not touch the save pointer.
    pub fn message_iter(&self) -> impl Iterator<Item = &Term> {
        self.entries.iter().filter_map(|e| match e {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Snapshot of all message terms (arrival order), heap-independent under the
    /// C4 flip so introspection callers can hold the result past the owning
    /// process's next GC. Mirrors the prior `Mailbox::peek_all`.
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

    /// Drain all message terms in arrival order, consuming the message portion
    /// of the inbox. Signals (and the high-priority queue) are discarded.
    /// Process-teardown only; not a BEAM-observable operation.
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
    pub fn message_token(&self, n: usize) -> Option<Option<&SeqTraceToken>> {
        self.message_iter_entries()
            .nth(n)
            .map(|token| token.installable())
    }

    /// Iterate the per-message token slots in arrival order (signals skipped).
    fn message_iter_entries(&self) -> impl Iterator<Item = &MsgToken> {
        self.entries.iter().filter_map(|e| match e {
            InboxEntry::Message { token, .. } => Some(token),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Clear the seq_trace token on every queued message (backs
    /// `system_flag(reset_seq_trace, true)`).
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
        if let InboxEntry::Message {
            token, off_heap, ..
        } = &entry
        {
            self.remove_message_counts(1, message_gc_root_count(token, *off_heap));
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
        // Signals live at `i >= prio_count`, so this is a no-op for the signal
        // removals `remove_entry` serves; kept for the general contract that any
        // sub-prefix removal shrinks the priority region.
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
    pub fn convert_signal_in_place(&mut self, index: usize, term: Term, token: MsgToken) {
        self.convert_signal_in_place_with_residency(index, term, token, false);
    }

    /// Residency-aware counterpart of [`Self::convert_signal_in_place`]: a
    /// drained Exit/Down signal folded into a message for an `off_heap`-mode
    /// receiver lands in an off-heap fragment (its term took the same
    /// `Process::copy_message_home` path)
    /// and is excluded from the GC rootset. See
    /// [`Self::push_message_with_residency`].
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

#[cfg(test)]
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
