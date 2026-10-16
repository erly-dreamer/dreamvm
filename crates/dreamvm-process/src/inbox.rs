//! The arrival-ordered inbound queue for a process.
//!
//! [`Inbox`] keeps messages and ordinary process signals in one [`VecDeque`],
//! matching OTP's causal ordering. When a signal becomes an `EXIT` or `DOWN`
//! message, it is converted at its original queue position. Sequence-trace
//! tokens travel in the same [`InboxEntry::Message`] as their message.
//!
//! A pending direct kill prevents bytecode and trap resumption, but stays at
//! its original signal position behind earlier relationship effects. The
//! separate priority lane contains EEP-76 messages. Resident message and
//! signal words are exposed through [`Inbox::visit_roots_mut`] for copying GC.
//! Cross-owner staged signals retain move-only detached owners until
//! destination installation.

use std::collections::VecDeque;

use std::num::NonZeroU64;

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use std::sync::{Arc, Condvar, Mutex};

use dreamvm_gc::{
    ProcessDetachedMessageRootBatch, ProcessRegionFragmentInstallPreparationFailure,
    ProcessRegionOwnedTermCohortInstallPreparationFailure,
    ProcessRegionOwnedTermImportBatchInstallPreparationFailure,
    ProcessRegionOwnedTermTermBuildPreparationFailure, ProcessRegionRootAdmission,
    ProcessTermScope, Rootset,
};

use dreamvm_resources::{OwnedBatchDrain, OwnedBatchQueue, PreparedOwnedBatch};
use dreamvm_term::Ref;

use dreamvm_term::{
    ExecutionWord, OwnedTerm, OwnedTermCohort, PreparedTermBuildPlan,
    RegionSetFragmentInstallFailure, RegionSetTermBuildRejection, SchedulerTermLease,
};

use crate::signal_queue::{
    MonitorObject, Signal, SystemTaskKind, has_pending_observable_exit_over,
    has_pending_trap_interrupt_exit_over, is_high_priority, pending_fatal_exit_over,
};

use crate::signal_queue::{ResidentSignalExitOrigin, SignalExecutionRootKind};
use crate::signals::ExitReason;

// ---------------------------------------------------------------------------
// InboxEntry
// ---------------------------------------------------------------------------

/// One slot in the unified arrival-ordered inbox.
///
/// `Signal` is boxed so the enum stays small: the overwhelmingly common
/// `Message` carries a process-heap word and its resident trace token. Signals
/// are boxed because they are less frequent than messages.
#[derive(Debug)]
pub enum InboxEntry {
    /// A plain message delivered by `send`, with its optional seq_trace token.
    ///
    /// The token is boxed (and `None` for almost every message) for the same
    /// fan-out reason the prior parallel `mailbox_tokens` queue boxed it: a
    /// `None` slot is a single null pointer.
    Message {
        /// The process-heap word (arrival order; what `receive` scans).
        term: ExecutionWord,

        /// The resident three-state token. Its live label, when present, is a
        /// word in the same process heap as `term`.
        token: ResidentInboxMsgToken,

        /// Exact selected publication, stable across heap moves and deque edits.
        publication_epoch: Option<NonZeroU64>,
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal(Box<Signal>),
}

/// Exact identity of one selected message after mailbox publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct SelectedInboxMessageBookmark {
    priority: bool,
    epoch: NonZeroU64,
}

/// Preallocated selected mailbox rewrite for one purpose-specific flush.
///
/// Classification and every allocation complete before the caller mutates the
/// process heap. The later commit only moves retained entries into the exact
/// reserved deques and updates scalar accounting.
#[doc(hidden)]
pub struct PreparedResidentMessageFlush {
    priority_remove: Box<[bool]>,
    ordinary_remove: Box<[bool]>,
    priority_kept: VecDeque<InboxEntry>,
    ordinary_kept: VecDeque<InboxEntry>,
    final_removals: u64,
}

/// Why a selected mailbox flush could not be prepared without mutation.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMessageFlushPreparationFailure<E> {
    /// Exact decision or retained-entry scratch could not be reserved.
    Capacity,
    /// One resident message could not be classified under its owner borrow.
    Classify(E),
    /// The nonrepeating mailbox removal generation would be exhausted.
    GenerationExhausted,
}

#[inline]
fn message_gc_root_count(token: &ResidentInboxMsgToken) -> usize {
    token.gc_root_count()
}

/// Scalar state of one live sequential-trace token stored beside a mailbox
/// message.
///
/// The arbitrary label is deliberately absent. The owner-scoped heap install
/// fills that label into the publication candidate's second word slot. This
/// metadata cannot manufacture a resident value or inspect an installed word.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceMetadata {
    generation: Option<crate::seq_trace_generation::SeqTraceGenerationStamp>,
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
            metadata: self.into_metadata(),
        }
    }

    fn into_metadata(self) -> ResidentSeqTraceMetadata {
        ResidentSeqTraceMetadata {
            generation: None,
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

/// Exact sequence-token purpose for a scheduler-owned mailbox insertion.
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageTokenPurpose {
    Preserve,
    Reset,
    Install(InboxSeqTraceTokenMetadata),
}

// OTP's unsigned_val strips the four immediate tag bits. The process
// retains a full Uint counter; only token publication uses make_small's
// signed sixty-bit projection.

pub(crate) const fn seq_trace_counter_from_serial(serial: i64) -> u64 {
    (serial as u64) & ((1_u64 << 60) - 1)
}

pub(crate) const fn seq_trace_serial_from_counter(counter: u64) -> i64 {
    ((counter << 4) as i64) >> 4
}

impl ResidentSeqTraceMetadata {
    pub(crate) fn selected_default(
        generation: crate::SeqTraceGenerationStamp,
        sender: dreamvm_term::Pid,
        last_count: u64,
    ) -> Self {
        Self {
            generation: Some(generation),
            serial_prev: seq_trace_serial_from_counter(last_count),
            serial_curr: 0,
            send: false,
            recv: false,
            print: false,
            timestamp: false,
            monotonic_timestamp: false,
            strict_monotonic_timestamp: false,
            sender: Some(sender),
        }
    }

    /// Read one validated sequential-token flag.
    #[doc(hidden)]
    pub fn selected_flag(&self, flag: crate::SeqTraceFlag) -> bool {
        match flag {
            crate::SeqTraceFlag::Send => self.send,
            crate::SeqTraceFlag::Receive => self.recv,
            crate::SeqTraceFlag::Print => self.print,
            crate::SeqTraceFlag::Timestamp => self.timestamp,
            crate::SeqTraceFlag::MonotonicTimestamp => self.monotonic_timestamp,
            crate::SeqTraceFlag::StrictMonotonicTimestamp => self.strict_monotonic_timestamp,
        }
    }

    /// Replace one validated flag on an unpublished metadata snapshot.
    #[doc(hidden)]
    pub fn selected_replace_flag(&mut self, flag: crate::SeqTraceFlag, value: bool) {
        match flag {
            crate::SeqTraceFlag::Send => self.send = value,
            crate::SeqTraceFlag::Receive => self.recv = value,
            crate::SeqTraceFlag::Print => self.print = value,
            crate::SeqTraceFlag::Timestamp => self.timestamp = value,
            crate::SeqTraceFlag::MonotonicTimestamp => self.monotonic_timestamp = value,
            crate::SeqTraceFlag::StrictMonotonicTimestamp => {
                self.strict_monotonic_timestamp = value
            }
        }
    }

    /// Preserve every independently selected flag in the whole token tuple.
    #[doc(hidden)]
    pub fn selected_flag_bits(&self) -> i64 {
        (if self.send { 1 } else { 0 })
            | (if self.recv { 2 } else { 0 })
            | (if self.print { 4 } else { 0 })
            | (if self.timestamp { 8 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                16
            } else {
                0
            })
            | (if self.monotonic_timestamp { 32 } else { 0 })
    }

    /// Read the exact signed token serials.
    #[doc(hidden)]
    pub fn selected_serial_pair(&self) -> (i64, i64) {
        (self.serial_prev, self.serial_curr)
    }

    /// Prepare the local child's synthetic reply hop from its inherited serial.
    #[doc(hidden)]
    pub fn selected_spawn_reply(&self, child: dreamvm_term::Pid) -> Self {
        let mut reply = self.clone();
        reply.serial_prev = self.serial_curr;
        reply.serial_curr = seq_trace_serial_from_counter(
            seq_trace_counter_from_serial(self.serial_curr).wrapping_add(1),
        );
        reply.sender = Some(child);
        reply
    }

    /// Join an immutable detached label to this exact stamped snapshot.
    #[doc(hidden)]
    pub fn with_owned_label(self, label: OwnedTerm) -> OwnedSeqTraceToken {
        OwnedSeqTraceToken::new(label, self)
    }

    /// Replace the direct call's validated signed sixty-bit serials.
    #[doc(hidden)]
    pub fn selected_replace_serial(&mut self, previous: i64, current: i64) {
        self.serial_prev = previous;
        self.serial_curr = current;
    }

    /// Read the token sender, using the exact current owner for a fresh token.
    #[doc(hidden)]
    pub fn selected_sender(&self, owner: &dreamvm_term::Pid) -> dreamvm_term::Pid {
        self.sender.clone().unwrap_or_else(|| owner.clone())
    }

    pub(crate) fn generation_stamp(
        &self,
    ) -> Option<crate::seq_trace_generation::SeqTraceGenerationStamp> {
        self.generation.clone()
    }

    /// Whether these token fields belong to the VM's active reset generation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.generation
            .as_ref()
            .is_none_or(|stamp| stamp.is_current())
    }

    fn admit_destination(&mut self, service: &crate::SeqTraceResetGeneration) {
        match &self.generation {
            None => self.generation = Some(service.stamp()),
            Some(stamp) if stamp.belongs_to(service) => {}
            Some(_) => self.generation = Some(service.invalid_stamp()),
        }
    }

    pub(crate) fn snapshot(token: &ResidentSeqTraceToken) -> Self {
        let Self {
            generation,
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
            generation: generation.clone(),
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
            generation,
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
        let _: &Option<crate::seq_trace_generation::SeqTraceGenerationStamp> = generation;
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

    /// Serial installed in the receiver's process-local trace counters.
    pub(crate) const fn arriving_serial(&self) -> u64 {
        seq_trace_counter_from_serial(self.serial_curr)
    }

    fn into_wire_parts(self, owner: dreamvm_term::Pid) -> (i64, i64, dreamvm_term::Pid, i64) {
        let ts_bits = (if self.timestamp { 0x08 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                0x10
            } else {
                0
            })
            | (if self.monotonic_timestamp { 0x20 } else { 0 });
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

    fn into_receive_event_parts(self) -> (i64, i64, Option<dreamvm_term::Pid>, i64) {
        let ts_bits = (if self.timestamp { 0x08 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                0x10
            } else {
                0
            })
            | (if self.monotonic_timestamp { 0x20 } else { 0 });
        let flags = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        (flags, self.serial_curr, self.sender, self.serial_prev)
    }

    pub(crate) fn selected_introspect_parts(
        &self,
        owner: dreamvm_term::Pid,
    ) -> (i64, i64, dreamvm_term::Pid, i64) {
        let ts_bits = (if self.timestamp { 0x08 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                0x10
            } else {
                0
            })
            | (if self.monotonic_timestamp { 0x20 } else { 0 });
        let flags = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        (
            flags,
            self.serial_curr,
            self.sender.clone().unwrap_or(owner),
            self.serial_prev,
        )
    }
}

/// Move-only selected sequential-trace token awaiting wire conversion.
///
/// The arbitrary label remains an owned term. Distribution consumes it beside
/// these scalar fields and builds the canonical five-tuple at the connection;
/// no source resident tuple or legacy term is manufactured.
#[derive(Debug)]
#[doc(hidden)]
pub struct OwnedSeqTraceToken {
    label: OwnedTerm,
    metadata: ResidentSeqTraceMetadata,
}

impl OwnedSeqTraceToken {
    /// Whether the token belongs to its VM's active reset generation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.metadata.is_current()
    }

    /// Retain the exact scalar stamp for a derived sequential event.
    #[doc(hidden)]
    pub fn event_generation(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.metadata.generation_stamp()
    }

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
                generation: None,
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

    /// Consume the exact local receive-event roles.
    ///
    /// Unlike the distribution wire form, a missing sender stays absent so
    /// the destination builder can emit OTP's `undefined` atom.
    #[doc(hidden)]
    pub fn into_receive_event_parts(self) -> (OwnedTerm, i64, i64, Option<dreamvm_term::Pid>, i64) {
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_receive_event_parts();
        (label, flags, serial, sender, last_count)
    }

    /// Consume the exact local SEND-event roles.
    ///
    /// A token prepared by the sender always carries that sender identity.
    /// Absence is returned explicitly so the provider can fail closed rather
    /// than inventing an ambient process owner.
    #[doc(hidden)]
    pub fn try_into_send_event_parts(
        self,
    ) -> Result<(OwnedTerm, i64, i64, dreamvm_term::Pid, i64), Self> {
        if self.metadata.sender.is_none() {
            return Err(self);
        }
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_receive_event_parts();
        Ok((
            label,
            flags,
            serial,
            sender.expect("the selected SEND token retained its sender"),
            last_count,
        ))
    }
}

/// Destination-neutral selected user-send payload.
///
/// The message and optional live sequential token are immutable owned roots.
/// A local mailbox, process alias, channel alias, or distribution terminal
/// consumes this carrier exactly once. No destination-specific resident word
/// or heap authority is retained here.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "an owned send payload must publish or retire"]
pub struct ResidentOwnedSendPayload {
    message: OwnedTerm,
    token: Option<OwnedSeqTraceToken>,
}

impl ResidentOwnedSendPayload {
    pub(crate) fn new(message: OwnedTerm, token: Option<OwnedSeqTraceToken>) -> Self {
        Self { message, token }
    }

    /// Form one tokenless selected payload from an off-VM canonical source.
    #[doc(hidden)]
    pub fn from_owned_message(message: OwnedTerm) -> Self {
        Self {
            message,
            token: None,
        }
    }

    /// Convert this destination-neutral source into one local user message.
    #[doc(hidden)]
    pub fn into_local_message(
        self,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> ResidentStagedMessage {
        let roles = Vec::with_capacity(2);
        self.into_local_message_with_storage(priority, from, roles)
    }

    /// Convert this source with destination-reserved role storage.
    #[doc(hidden)]
    pub fn into_local_message_with_storage(
        self,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
        mut roles: Vec<OwnedTerm>,
    ) -> ResidentStagedMessage {
        let Self { message, token } = self;
        assert!(roles.is_empty());
        assert!(roles.capacity() > usize::from(token.is_some()));
        roles.push(message);
        let token = match token {
            None => ResidentStagedSeqTrace::Reset,
            Some(OwnedSeqTraceToken { label, metadata }) => {
                roles.push(label);
                ResidentStagedSeqTrace::Live(metadata)
            }
        };
        ResidentStagedMessage::from_owned_source(roles, token, priority, from)
            .expect("one destination-neutral send retains its declared roles")
    }

    /// Split the exact payload and optional distribution token.
    #[doc(hidden)]
    pub fn into_owned_parts(self) -> (OwnedTerm, Option<OwnedSeqTraceToken>) {
        (self.message, self.token)
    }

    /// Bind one native `exit/2` source to a local process signal.
    ///
    /// The caller supplies destination-reserved role storage, so the
    /// conversion cannot refuse after the sender's sequential token advances.
    /// A tokenless exit deliberately carries the reset state, while a live
    /// token contributes its immutable label beside an abnormal reason.
    #[doc(hidden)]
    pub fn into_exit_signal_with_storage(
        self,
        from: dreamvm_term::Pid,
        normal_kills: bool,
        mut roots: Vec<OwnedTerm>,
    ) -> ResidentSignalPublicationRecipe {
        let Self { message, token } = self;
        assert!(roots.is_empty());
        let reason = match message.as_portable_atom().map(|atom| atom.as_str()) {
            Some("normal") => ResidentSignalExitKind::Normal,
            Some("kill") => ResidentSignalExitKind::Kill,
            _ => ResidentSignalExitKind::Abnormal,
        };
        let root_count = usize::from(matches!(reason, ResidentSignalExitKind::Abnormal))
            + usize::from(token.is_some());
        assert!(roots.capacity() >= root_count);
        if matches!(reason, ResidentSignalExitKind::Abnormal) {
            roots.push(message);
        } else {
            drop(message);
        }
        let trace = token.map(|OwnedSeqTraceToken { label, metadata }| {
            roots.push(label);
            metadata
        });
        ResidentSignalPublicationRecipe {
            roots: (!roots.is_empty()).then_some(ResidentSignalOwnedRoots::Batch(roots)),
            kind: ResidentSignalRecipeKind::Exit {
                from,
                origin: ResidentSignalExitOrigin::LocalSource,
                reason,
                link_exit: false,
                normal_kills,
                trace,
                priority: false,
            },
        }
    }

    /// Bind this source to one process-alias signal recipe.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unchanged move-only payload without another allocation"
    )]
    pub fn into_alias_signal(
        self,
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
    ) -> Result<ResidentSignalPublicationRecipe, Self> {
        let root_count = 1 + usize::from(self.token.is_some());
        let mut roots = Vec::new();
        if roots.try_reserve_exact(root_count).is_err() {
            return Err(self);
        }
        let Self { message, token } = self;
        roots.push(message);
        let token = match token {
            None => ResidentStagedSeqTrace::Reset,
            Some(OwnedSeqTraceToken { label, metadata }) => {
                roots.push(label);
                ResidentStagedSeqTrace::Live(metadata)
            }
        };
        Ok(ResidentSignalPublicationRecipe {
            roots: Some(ResidentSignalOwnedRoots::Batch(roots)),
            kind: ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            },
        })
    }

    /// Bind this source with destination-reserved role storage.
    #[doc(hidden)]
    pub fn into_alias_signal_with_storage(
        self,
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
        mut roots: Vec<OwnedTerm>,
    ) -> ResidentSignalPublicationRecipe {
        assert!(roots.is_empty());
        assert!(roots.capacity() > usize::from(self.token.is_some()));
        let Self { message, token } = self;
        roots.push(message);
        let token = match token {
            None => ResidentStagedSeqTrace::Reset,
            Some(OwnedSeqTraceToken { label, metadata }) => {
                roots.push(label);
                ResidentStagedSeqTrace::Live(metadata)
            }
        };
        ResidentSignalPublicationRecipe {
            roots: Some(ResidentSignalOwnedRoots::Batch(roots)),
            kind: ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            },
        }
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceToken {
    pub(crate) label: ExecutionWord,
    pub(crate) metadata: ResidentSeqTraceMetadata,
}

impl ResidentSeqTraceToken {
    pub(crate) fn selected_from_built(
        label: dreamvm_gc::ProcessBuiltTerm,
        metadata: ResidentSeqTraceMetadata,
        owner_nil: ExecutionWord,
    ) -> Self {
        let mut token = Self {
            label: owner_nil,
            metadata,
        };
        label.publish_into(&mut token.label);
        token
    }

    pub(crate) fn is_current(&self) -> bool {
        self.metadata.is_current()
    }

    pub(crate) fn prepared_for_send(
        &self,
        sender: dreamvm_term::Pid,
        clock: u64,
        lastcnt: u64,
    ) -> Self {
        let mut prepared = Self {
            label: self.label,
            metadata: ResidentSeqTraceMetadata::snapshot(self),
        };
        prepared.advance_for_send(sender, clock, lastcnt);
        prepared
    }

    pub(crate) fn advance_for_send(&mut self, sender: dreamvm_term::Pid, clock: u64, lastcnt: u64) {
        self.metadata.serial_curr = seq_trace_serial_from_counter(clock);
        self.metadata.serial_prev = seq_trace_serial_from_counter(lastcnt);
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
                generation: None,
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

#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxMsgToken {
    Undefined,
    Nil,
    Token(ResidentSeqTraceToken),
    /// A delivered monitor `DOWN` and its ordinary sequential-trace state.
    ///
    /// The special carrier is boxed so the existing inline live-token variant
    /// continues to determine [`InboxEntry`] size. Ordinary messages therefore
    /// pay no per-entry storage cost for demonitor flush metadata.
    MonitorDown(ResidentMonitorDownMessageBox),
}

/// Exact rootless identity of one selected receive candidate.
///
/// The token carries only the mailbox lane, physical slot, and the inbox's
/// nonrepeating receive generation. It cannot expose the payload or live trace
/// label and cannot remove an entry by itself. An active interpreter task or
/// bounded native detach retains it; every inbox terminal revalidates the
/// complete coordinate before changing a cursor or entry.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentReceiveCandidate {
    lane: ResidentReceiveLane,
    index: usize,
    generation: core::num::NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidentReceiveLane {
    Priority,
    Ordinary,
}

/// Independent selected native-mailbox scan position.
///
/// These cursors never read or modify the BEAM receive save pointers. A
/// mailbox removal changes the shared generation and conservatively restarts
/// both lanes, while tail publication lets each lane continue incrementally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentMailboxAwaitCursor {
    priority: usize,
    ordinary: usize,
    generation: core::num::NonZeroU64,
}

/// Exact rootless coordinate selected by one native mailbox-await scan.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ResidentMailboxAwaitCandidate {
    lane: ResidentReceiveLane,
    index: usize,
    generation: core::num::NonZeroU64,
}

impl ResidentReceiveCandidate {
    /// Rootless generation used to correlate one interpreter request.
    #[must_use]
    #[doc(hidden)]
    pub const fn generation(&self) -> core::num::NonZeroU64 {
        self.generation
    }
}

/// Why an exact selected receive candidate no longer names the mailbox front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentReceiveCandidateRejection {
    /// The mailbox cursor, removal generation, or physical lane changed.
    Stale,
    /// The receive generation can no longer advance without reuse.
    GenerationExhausted,
}

#[derive(Debug)]
struct ResidentMonitorDownMessage {
    monitor_ref: Ref,
    token: ResidentInboxMsgToken,
}

/// One-pointer cold carrier for a delivered monitor `DOWN` identity.
///
/// Construction reserves exact backing fallibly before the inbox reservation
/// can consume publication authority. The wrapper is private so no generic
/// mailbox-purpose tag or resident token capability escapes this module.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentMonitorDownMessageBox(Box<[ResidentMonitorDownMessage; 1]>);

impl ResidentMonitorDownMessageBox {
    fn try_new(monitor_ref: Ref) -> Result<Self, std::collections::TryReserveError> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1)?;
        storage.push(ResidentMonitorDownMessage {
            monitor_ref,
            token: ResidentInboxMsgToken::Undefined,
        });
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one prepared DOWN carrier retains one slot"));
        Ok(Self(storage))
    }

    fn monitor_ref(&self) -> &Ref {
        &self.0[0].monitor_ref
    }

    fn token(&self) -> &ResidentInboxMsgToken {
        &self.0[0].token
    }

    fn token_mut(&mut self) -> &mut ResidentInboxMsgToken {
        &mut self.0[0].token
    }

    fn install_token(mut self, token: ResidentInboxMsgToken) -> Self {
        debug_assert!(matches!(self.0[0].token, ResidentInboxMsgToken::Undefined));
        self.0[0].token = token;
        self
    }

    fn into_token(mut self) -> ResidentInboxMsgToken {
        std::mem::replace(&mut self.0[0].token, ResidentInboxMsgToken::Undefined)
    }
}

impl ResidentInboxMsgToken {
    fn admit_seq_trace_destination(&mut self, service: &crate::SeqTraceResetGeneration) {
        match self {
            Self::Token(token) => token.metadata.admit_destination(service),
            Self::MonitorDown(message) => message.token_mut().admit_seq_trace_destination(service),
            Self::Undefined | Self::Nil => {}
        }
    }

    fn reset_stale_seq_trace(&mut self) -> usize {
        match self {
            Self::Token(token) if !token.is_current() => self.reset_seq_trace(),
            Self::MonitorDown(message) => message.token_mut().reset_stale_seq_trace(),
            _ => 0,
        }
    }

    fn gc_root_count(&self) -> usize {
        match self {
            Self::Undefined | Self::Nil => 1,
            Self::Token(_) => 2,
            Self::MonitorDown(message) => message.token().gc_root_count(),
        }
    }

    fn reset_seq_trace(&mut self) -> usize {
        let before = self.gc_root_count();
        match self {
            Self::MonitorDown(message) => {
                message.token_mut().reset_seq_trace();
            }
            Self::Undefined | Self::Nil | Self::Token(_) => *self = Self::Nil,
        }
        before - self.gc_root_count()
    }

    fn live_label(&self) -> Option<ExecutionWord> {
        match self {
            Self::Undefined | Self::Nil => None,
            Self::Token(token) => Some(token.label),
            Self::MonitorDown(message) => message.token().live_label(),
        }
    }

    fn live_trace_parts(&self) -> Option<(ExecutionWord, ResidentSeqTraceMetadata)> {
        match self {
            Self::Undefined | Self::Nil => None,
            Self::Token(token) => token
                .is_current()
                .then(|| (token.label, ResidentSeqTraceMetadata::snapshot(token))),
            Self::MonitorDown(message) => message.token().live_trace_parts(),
        }
    }

    fn live_label_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Undefined | Self::Nil => None,
            Self::Token(token) => {
                token.metadata.retain_scalar_contract();
                Some(&mut token.label)
            }
            Self::MonitorDown(message) => message.token_mut().live_label_mut(),
        }
    }

    pub(crate) fn monitor_down_ref(&self) -> Option<&Ref> {
        match self {
            Self::MonitorDown(message) => Some(message.monitor_ref()),
            Self::Undefined | Self::Nil | Self::Token(_) => None,
        }
    }

    pub(crate) fn into_seq_trace_token(self) -> Self {
        match self {
            Self::MonitorDown(message) => message.into_token(),
            token => token,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ResidentMessageTokenIntent {
    Preserve,
    Reset,
    User,
}

/// One staged mailbox payload with its exact token and priority intent.
///
/// Detached sources own their payload and optional live sequential-trace label
/// together. A same-owner copied source carries only a locator for the original
/// receiver Inbox root; it uses reset and owns no sender or receiver word.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a staged resident message must stage, publish, or retire"]
pub struct ResidentStagedMessage {
    source: ResidentStagedMessageSource,
    token: ResidentStagedSeqTrace,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the exact detached cohort remains inline so transferring a prepared message needs no new allocation"
)]
enum ResidentStagedMessageSource {
    ExactCurrent(dreamvm_term::RegionSetDetachedMailboxCohort),
    Owned(Vec<dreamvm_term::OwnedTerm>),
    SameOwner(SameOwnerInboxArrival),
}

#[derive(Debug)]
pub(crate) enum ResidentStagedSeqTrace {
    Preserve,
    Reset,
    Live(ResidentSeqTraceMetadata),
}

impl ResidentStagedMessage {
    /// Retain one selected system payload without changing the receiver token.
    ///
    /// VM-generated messages such as OS-signal notifications have no sending
    /// process token. They preserve the destination's current sequential-trace
    /// token rather than applying ordinary user-send reset semantics.
    #[doc(hidden)]
    pub fn try_from_selected_system_payload(
        payload: dreamvm_term::OwnedTerm,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Result<Self, dreamvm_term::OwnedTerm> {
        let mut source = Vec::new();
        if source.try_reserve_exact(1).is_err() {
            return Err(payload);
        }
        source.push(payload);
        match Self::from_owned_source(source, ResidentStagedSeqTrace::Preserve, false, from) {
            Ok(message) => Ok(message),
            Err(mut source) => Err(source
                .pop()
                .expect("the selected system source retains exactly one payload")),
        }
    }

    /// Retain one selected timer payload for ordinary mailbox publication.
    ///
    /// Timer delivery preserves the destination process's current sequential
    /// trace token. The returned recipe therefore owns exactly one canonical
    /// payload and carries no sender-side label or token mutation.
    #[doc(hidden)]
    pub fn try_from_selected_timer_payload(
        payload: dreamvm_term::OwnedTerm,
    ) -> Result<Self, dreamvm_term::OwnedTerm> {
        Self::try_from_selected_system_payload(
            payload,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                "clock_service",
            )),
        )
    }

    /// Couple one source-detached payload batch to its exact scalar token state.
    ///
    /// # Panics
    ///
    /// Panics if the source detacher and token disagree about whether a live
    /// label role exists. That mismatch is an internal producer invariant.
    #[doc(hidden)]
    pub(crate) fn from_exact_current_source(
        batch: ProcessDetachedMessageRootBatch,
        token: ResidentStagedSeqTrace,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Self {
        let cohort = batch.into_mailbox();
        assert_eq!(
            cohort.has_live_label(),
            matches!(token, ResidentStagedSeqTrace::Live(_)),
            "one staged resident message couples its exact payload, label, and token metadata"
        );
        Self {
            source: ResidentStagedMessageSource::ExactCurrent(cohort),
            token,
            priority,
            from,
        }
    }

    /// Couple one immutable owned source to its exact mailbox token state.
    ///
    /// Roles are payload first and, for a live token, label second. The source
    /// retains neither a sender word nor a Fragment coordinate.
    pub(crate) fn from_owned_source(
        source: Vec<dreamvm_term::OwnedTerm>,
        token: ResidentStagedSeqTrace,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Result<Self, Vec<dreamvm_term::OwnedTerm>> {
        let expected = 1 + usize::from(matches!(token, ResidentStagedSeqTrace::Live(_)));
        if source.len() != expected {
            return Err(source);
        }
        Ok(Self {
            source: ResidentStagedMessageSource::Owned(source),
            token,
            priority,
            from,
        })
    }

    /// Borrow OTP's exact message origin while this source remains staged.
    #[doc(hidden)]
    pub fn from(&self) -> &dreamvm_resources::SelectedMessageFrom {
        &self.from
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
#[doc(hidden)]
#[must_use = "a system-task reply recipe must prepare, stage, or retire"]
#[derive(Debug)]
enum ResidentSystemTaskReplyResult {
    SystemTask(bool),
    SuspensionTag(erly_symbols::Atom),
    ProcessFlag {
        reference: dreamvm_term::Ref,
        previous: Option<usize>,
    },
}

/// Canonical retained role for system-task or asynchronous suspension replies.
#[doc(hidden)]
#[must_use = "a caller reply recipe must prepare, stage, or retire"]
pub enum ResidentSystemTaskReplyRecipe {
    SystemTask {
        request_id: OwnedTerm,
        tag: erly_symbols::Atom,
        result: bool,
    },
    SuspensionTag {
        request_id: OwnedTerm,
        status: erly_symbols::Atom,
    },
    ProcessFlag {
        reference: dreamvm_term::Ref,
        previous: Option<usize>,
        inputs: Option<std::sync::Arc<dreamvm_term::OwnedTermCohort>>,
    },
}

/// Destination-built selected call-trace event.
///
/// The recipe retains portable identities and exact canonical owned argument
/// and result roles. The tracer builds `{trace, Tracee, call, {M, F, ArgsOrArity}}`
/// with the optional match-spec result after reserving the exact inbox route.
/// Source process words and execution coordinates never cross that boundary.
#[doc(hidden)]
#[must_use = "a call-trace recipe must prepare, stage, or retire"]
pub struct ResidentCallTraceRecipe {
    tracee: ResidentTraceIdentity,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    kind: ResidentCallTraceRecipeKind,
}

#[derive(Clone, Debug)]
enum ResidentTraceIdentity {
    Process(dreamvm_term::Pid),
    Port(dreamvm_term::Port),
}

impl ResidentTraceIdentity {
    fn into_process(self) -> dreamvm_term::Pid {
        match self {
            Self::Process(pid) => pid,
            Self::Port(_) => unreachable!("process trace constructors retain process identities"),
        }
    }
}

impl ResidentTracePortParts {
    /// Complete the scalar clock while retaining the exact original Port roles.
    #[doc(hidden)]
    pub fn select_port_timestamp(
        &mut self,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        match self {
            Self::PortSchedule {
                timestamp: original,
                ..
            }
            | Self::PortSendMessage {
                timestamp: original,
                ..
            }
            | Self::PortSendConnected {
                timestamp: original,
                ..
            }
            | Self::PortSendClosed {
                timestamp: original,
                ..
            }
            | Self::PortProcessEvent {
                timestamp: original,
                ..
            }
            | Self::PortNameEvent {
                timestamp: original,
                ..
            }
            | Self::PortOpen {
                timestamp: original,
                ..
            }
            | Self::PortClosed {
                timestamp: original,
                ..
            }
            | Self::PortReceive {
                timestamp: original,
                ..
            } => *original = timestamp,
            _ => unreachable!("clock completion retains a genuine Port recipe"),
        }
    }
}

/// Frozen OTP GC information, captured on one side of the collection.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ResidentGcTraceInfo {
    pub values: [usize; 12],
}

impl ResidentGcTraceInfo {
    pub const KEYS: [&'static str; 12] = [
        "wordsize",
        "old_heap_block_size",
        "heap_block_size",
        "mbuf_size",
        "recent_size",
        "stack_size",
        "old_heap_size",
        "heap_size",
        "bin_vheap_size",
        "bin_vheap_block_size",
        "bin_old_vheap_size",
        "bin_old_vheap_block_size",
    ];
}

/// One OTP process relationship event observed at its ordered publication.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ResidentRelationshipTraceOperation {
    Link,
    Unlink,
    GettingLinked,
    GettingUnlinked,
}

impl ResidentRelationshipTraceOperation {
    #[must_use]
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Unlink => "unlink",
            Self::GettingLinked => "getting_linked",
            Self::GettingUnlinked => "getting_unlinked",
        }
    }
}

/// An admitted relationship identity or the exact authored lexical argument.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentRelationshipTraceTarget {
    Pid(dreamvm_term::Pid),
    Owned(OwnedTerm),
}

/// Exact scheduler observation at a Port callback boundary.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum ResidentPortScheduleWhere {
    /// Immediate driver callback or driver start/flush operation.
    Operation(erly_symbols::Atom),
    /// The actual queued Port task execution boundary (`0` in OTP).
    Queued,
}

#[derive(Debug)]
enum ResidentCallTraceRecipeKind {
    PortSchedule {
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
    },
    PortSendMessage {
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        recipient_exists: bool,
    },
    PortSendConnected {
        receiver: dreamvm_term::Pid,
    },
    PortSendClosed {
        receiver: dreamvm_term::Pid,
    },
    PortProcessEvent {
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
    },
    PortNameEvent {
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
    },
    PortOpen {
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
    },
    PortClosed {
        reason: OwnedTerm,
    },
    PortReceive {
        message: OwnedTerm,
    },

    Spawn {
        spawned: bool,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
    },
    GarbageCollection {
        major: bool,
        start: bool,
        info: ResidentGcTraceInfo,
    },
    Schedule {
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
    },
    Call {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        arguments: Option<OwnedTerm>,
        result: Option<OwnedTerm>,
    },
    Return {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: Option<OwnedTerm>,
    },
    ExceptionFrom {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
        value: OwnedTerm,
    },
    Name {
        name: erly_symbols::Atom,
        registered: bool,
    },
    Relationship {
        operation: ResidentRelationshipTraceOperation,
        target: ResidentRelationshipTraceTarget,
    },
}

#[derive(Clone, Debug)]
enum ResidentCallTraceShape {
    PortSchedule {
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
    },
    PortSendMessage {
        receiver: dreamvm_term::Pid,
        recipient_exists: bool,
    },
    PortSendConnected {
        receiver: dreamvm_term::Pid,
    },
    PortSendClosed {
        receiver: dreamvm_term::Pid,
    },
    PortProcessEvent {
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
    },
    PortNameEvent {
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
    },
    PortOpen {
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
    },
    PortClosed,
    PortReceive,

    Spawn {
        spawned: bool,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
    },
    GarbageCollection {
        major: bool,
        start: bool,
        info: ResidentGcTraceInfo,
    },
    Schedule {
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
    },
    Call {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        arguments: bool,
        result: bool,
    },
    Return {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: bool,
    },
    ExceptionFrom {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
    },
    Name {
        name: erly_symbols::Atom,
        registered: bool,
    },
    Relationship {
        operation: ResidentRelationshipTraceOperation,
        target: Option<dreamvm_term::Pid>,
    },
}

/// Destination-built selected `exception_from` event.
///
/// The arbitrary exception value stays an immutable named owner until the
/// exact tracer scheduler installs `{trace, Tracee, exception_from, MFA,
/// {Class, Value}}` in the destination heap. The recipe carries no source
/// process word or executable authority.
#[doc(hidden)]
#[must_use = "an exception-from recipe must prepare, stage, or retire"]
pub struct ResidentExceptionFromTraceRecipe {
    inner: ResidentCallTraceRecipe,
}

/// Rootless authored target reported by one selected ordinary send event.
///
/// This is the exact source-level destination shape observed by OTP's ordinary
/// send tracing. It deliberately stays distinct from the resolved receiver
/// used by sequential tracing: a registered name is authored as an atom or
/// `{Name, Node}` while its successful sequential SEND event names the
/// resolved process or port.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSendTraceTarget {
    Pid(dreamvm_term::Pid),
    /// Any authored BEAM reference identity, including one projected from a
    /// MagicRef without retaining its payload.
    Alias(dreamvm_term::Ref),
    Port(dreamvm_term::Port),
    Registered(erly_symbols::Atom),
    RegisteredAtNode {
        name: erly_symbols::Atom,
        node: erly_symbols::Atom,
    },
}

/// Rootless resolved receiver reported by one selected sequential SEND event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSeqTraceSendReceiver {
    Pid(dreamvm_term::Pid),
    /// Any resolved BEAM reference identity, including a MagicRef identity.
    Alias(dreamvm_term::Ref),
    Port(dreamvm_term::Port),
    RegisteredAtNode {
        name: erly_symbols::Atom,
        node: erly_symbols::Atom,
    },
}

/// OTP operation selected by the target-liveness observation made before one
/// ordinary send event is published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSendTraceOperation {
    Send,
    SendToNonExistingProcess,
    Receive,
}

/// Destination-built ordinary selected send trace.
#[doc(hidden)]
#[must_use = "a send-trace recipe must prepare, stage, or retire"]
pub struct ResidentSendTraceRecipe {
    message: OwnedTerm,
    tracee: dreamvm_term::Pid,
    target: ResidentSendTraceRecipeTarget,
    operation: ResidentSendTraceOperation,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

type ResidentSendTracePreparedParts = (
    Vec<OwnedTerm>,
    PreparedTermBuildPlan,
    dreamvm_term::Pid,
    Option<ResidentSendTraceTarget>,
    ResidentSendTraceOperation,
    dreamvm_trace::message::TraceTimestampSnapshot,
);

impl ResidentSendTraceRecipe {
    /// The exact source process used for built-in tracer self suppression.
    pub fn tracee(&self) -> &dreamvm_term::Pid {
        &self.tracee
    }
}

/// Exact move-only parts of a selected trace event for an IP tracer port.
///
/// The port encoder receives canonical identities and scalar observations,
/// while arbitrary message, target, and exception values remain named owned
/// sources. No process word or destination heap authority crosses this seam.
#[doc(hidden)]
#[must_use = "port trace parts must encode, publish, or retire"]
pub enum ResidentTracePortParts {
    /// `{trace, Port, in | out, Where}` with an optional timestamp.
    PortSchedule {
        tracee: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, send, Message, Receiver}` with the exact authored message.
    PortSendMessage {
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
        recipient_exists: bool,
    },
    /// `{trace, Port, send, {Port, connected}, Receiver}` with an optional timestamp.
    PortSendConnected {
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, send, closed, Receiver}` with an optional timestamp.
    PortSendClosed {
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, Operation, Peer}` for an exact process relationship.
    PortProcessEvent {
        tracee: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, Operation, Name}` for exact registration metadata.
    PortNameEvent {
        tracee: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, open, Owner, DriverAtom}` with an optional timestamp.
    PortOpen {
        tracee: dreamvm_term::Port,
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, closed, Reason}` with the exact original reason source.
    PortClosed {
        tracee: dreamvm_term::Port,
        reason: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    PortReceive {
        tracee: dreamvm_term::Port,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },

    /// `{trace, Parent, spawn, Child, {Module, Function, Arguments}}`.
    Spawn {
        spawned: bool,
        tracee: dreamvm_term::Pid,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// Frozen GC event and its physical heap counters.
    GarbageCollection {
        tracee: dreamvm_term::Pid,
        major: bool,
        start: bool,
        info: ResidentGcTraceInfo,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// Exact scheduler event with its canonical current MFA, or zero.
    Schedule {
        tracee: dreamvm_term::Pid,
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, link | unlink | getting_linked | getting_unlinked, Target}`.
    Relationship {
        tracee: dreamvm_term::Pid,
        operation: ResidentRelationshipTraceOperation,
        target: ResidentRelationshipTraceTarget,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, register | unregister, Name}` and its timestamped form.
    Name {
        tracee: dreamvm_term::Pid,
        name: erly_symbols::Atom,
        registered: bool,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, exit, Reason}` and its timestamped form.
    Exit {
        tracee: dreamvm_term::Pid,
        reason: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, call, MFA}` with optional match-spec result and timestamp.
    Call {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        arguments: Option<OwnedTerm>,
        result: Option<OwnedTerm>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, return_from, MFA, Value}`.
    ReturnFrom {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, return_to, MFA}`.
    ReturnTo {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, exception_from, MFA, {Class, Value}}`.
    ExceptionFrom {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, send, Message, Target}` or its dead-target variant.
    Send {
        tracee: dreamvm_term::Pid,
        message: OwnedTerm,
        target: ResidentTracePortTarget,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, 'receive', Message}` and its timestamped form.
    Receive {
        tracee: dreamvm_term::Pid,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
}

/// The exact authored target named in a selected send trace.
#[doc(hidden)]
#[must_use = "an authored trace target must encode or retire"]
pub enum ResidentTracePortTarget {
    /// Identity or registered name observed before routing.
    Rootless(ResidentSendTraceTarget),
    /// Invalid authored target detached from the sender's heap.
    Owned(OwnedTerm),
}

#[derive(Clone, Debug)]
enum ResidentSendTraceRecipeTarget {
    Rootless(ResidentSendTraceTarget),
    Owned(OwnedTerm),
    None,
}

/// Destination-built selected sequential SEND event.
#[doc(hidden)]
#[must_use = "a sequential-trace send recipe must prepare, stage, or retire"]
pub struct ResidentSeqTraceSendRecipe {
    generation: Option<crate::SeqTraceGenerationStamp>,
    message: OwnedTerm,
    label: OwnedTerm,
    last_count: i64,
    serial: i64,
    sender: dreamvm_term::Pid,
    receiver: ResidentSeqTraceSendReceiver,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

/// Destination-built process-exit trace message.
///
/// The exact selected owner-exit reason remains an immutable named owner until
/// the tracer scheduler installs `{trace, Tracee, exit, Reason}` (or its
/// timestamped `trace_ts` form) in the tracer's process heap. The recipe never
/// carries a raw source-heap word.
#[doc(hidden)]
#[must_use = "an exit-trace recipe must prepare, stage, or retire"]
pub struct ResidentExitTraceRecipe {
    reason: OwnedTerm,
    tracee: dreamvm_term::Pid,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResidentSeqTraceEventTarget {
    Receive(dreamvm_term::Pid),
    Print,
}

/// Destination-built sequential-trace receive or print event.
///
/// The arbitrary message and token label remain two immutable named owners
/// until the tracer installs the canonical event. Receive events carry their
/// destination PID; print events carry nil. Retries preserve the timestamp,
/// serial metadata, and exact VM reset stamp without a resident word.
#[doc(hidden)]
#[must_use = "a sequential-trace event recipe must prepare, stage, or retire"]
pub struct ResidentSeqTraceReceiveRecipe {
    generation: Option<crate::SeqTraceGenerationStamp>,
    message: OwnedTerm,
    label: OwnedTerm,
    last_count: i64,
    serial: i64,
    sender: Option<dreamvm_term::Pid>,
    receiver: ResidentSeqTraceEventTarget,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

impl std::fmt::Debug for ResidentSendTraceRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSendTraceRecipe")
            .field("tracee", &self.tracee)
            .field("target", &self.target)
            .field("operation", &self.operation)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ResidentSeqTraceSendRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSeqTraceSendRecipe")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

enum ResidentSendTracePlanPreparationFailure {
    Retry(ResidentSendTraceRecipe),
    Fatal(ResidentSendTraceRecipe),
}

enum ResidentSeqTraceSendPlanPreparationFailure {
    Retry(ResidentSeqTraceSendRecipe),
    Fatal(ResidentSeqTraceSendRecipe),
}

impl ResidentSendTraceRecipe {
    /// Consume the exact source recipe for a source-free IP port encoder.
    #[doc(hidden)]
    pub fn into_selected_port_parts(self) -> ResidentTracePortParts {
        if self.operation == ResidentSendTraceOperation::Receive {
            return ResidentTracePortParts::Receive {
                tracee: self.tracee,
                message: self.message,
                timestamp: self.timestamp,
            };
        }
        ResidentTracePortParts::Send {
            tracee: self.tracee,
            message: self.message,
            target: match self.target {
                ResidentSendTraceRecipeTarget::Rootless(target) => {
                    ResidentTracePortTarget::Rootless(target)
                }
                ResidentSendTraceRecipeTarget::Owned(target) => {
                    ResidentTracePortTarget::Owned(target)
                }
                ResidentSendTraceRecipeTarget::None => {
                    unreachable!("a send trace has an authored target")
                }
            },
            operation: self.operation,
            timestamp: self.timestamp,
        }
    }

    #[doc(hidden)]
    pub fn new(
        message: OwnedTerm,
        tracee: dreamvm_term::Pid,
        target: ResidentSendTraceTarget,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        assert_ne!(operation, ResidentSendTraceOperation::Receive);
        Self {
            message,
            tracee,
            target: ResidentSendTraceRecipeTarget::Rootless(target),
            operation,
            timestamp,
        }
    }

    /// Keep a copied receiver message for one ordinary enqueue trace.
    #[doc(hidden)]
    pub fn receive(
        message: OwnedTerm,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            message,
            tracee,
            target: ResidentSendTraceRecipeTarget::None,
            operation: ResidentSendTraceOperation::Receive,
            timestamp,
        }
    }

    /// Form the trace event for an arbitrary invalid authored target detached
    /// from the scheduler's named target-argument source role.
    ///
    /// This is the only ordinary-send recipe shape that owns the target term.
    /// It exists for OTP's trace-before-`badarg` non-tuple path and never
    /// supplies a sequential SEND receiver.
    #[doc(hidden)]
    pub fn with_owned_target(
        message: OwnedTerm,
        tracee: dreamvm_term::Pid,
        target: OwnedTerm,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        assert_ne!(operation, ResidentSendTraceOperation::Receive);
        Self {
            message,
            tracee,
            target: ResidentSendTraceRecipeTarget::Owned(target),
            operation,
            timestamp,
        }
    }

    fn root_count(&self) -> usize {
        1 + usize::from(matches!(
            &self.target,
            ResidentSendTraceRecipeTarget::Owned(_)
        ))
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    fn into_prepared_parts(
        self,
    ) -> Result<ResidentSendTracePreparedParts, ResidentSendTracePlanPreparationFailure> {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let root_count = self.root_count();
        let target = match &self.target {
            ResidentSendTraceRecipeTarget::Rootless(target) => Some(target.clone()),
            ResidentSendTraceRecipeTarget::Owned(_) | ResidentSendTraceRecipeTarget::None => None,
        };
        let operation = self.operation;
        let timestamp = self.timestamp;
        let plan_tracee = self.tracee.clone();
        let plan_target = target.clone();
        let plan = match PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let trace = builder.atom(erly_symbols::Atom::known(match timestamp {
                TraceTimestampSnapshot::None => "trace",
                _ => "trace_ts",
            }))?;
            let tracee = builder.pid(plan_tracee)?;
            let operation_atom = builder.atom(erly_symbols::Atom::known(match operation {
                ResidentSendTraceOperation::Send => "send",
                ResidentSendTraceOperation::SendToNonExistingProcess => {
                    "send_to_non_existing_process"
                }
                ResidentSendTraceOperation::Receive => "receive",
            }))?;
            let message = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let target = match (operation, plan_target) {
                (ResidentSendTraceOperation::Receive, _) => None,
                (_, Some(ResidentSendTraceTarget::Pid(pid))) => Some(builder.pid(pid)?),
                (_, Some(ResidentSendTraceTarget::Alias(alias))) => Some(builder.reference(alias)?),
                (_, Some(ResidentSendTraceTarget::Port(port))) => Some(builder.port(port)?),
                (_, Some(ResidentSendTraceTarget::Registered(atom))) => Some(builder.atom(atom)?),
                (_, Some(ResidentSendTraceTarget::RegisteredAtNode { name, node })) => {
                    let name = builder.atom(name)?;
                    let node = builder.atom(node)?;
                    Some(builder.tuple(&[name, node])?)
                }
                (_, None) => Some(
                    builder.existing(
                        roots
                            .get(1)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                ),
            };
            let event = match timestamp {
                TraceTimestampSnapshot::None => match target {
                    Some(target) => {
                        builder.tuple(&[trace, tracee, operation_atom, message, target])?
                    }
                    None => builder.tuple(&[trace, tracee, operation_atom, message])?,
                },
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    match target {
                        Some(target) => builder.tuple(&[
                            trace,
                            tracee,
                            operation_atom,
                            message,
                            target,
                            timestamp,
                        ])?,
                        None => {
                            builder.tuple(&[trace, tracee, operation_atom, message, timestamp])?
                        }
                    }
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    match target {
                        Some(target) => builder.tuple(&[
                            trace,
                            tracee,
                            operation_atom,
                            message,
                            target,
                            timestamp,
                        ])?,
                        None => {
                            builder.tuple(&[trace, tracee, operation_atom, message, timestamp])?
                        }
                    }
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    match target {
                        Some(target) => builder.tuple(&[
                            trace,
                            tracee,
                            operation_atom,
                            message,
                            target,
                            timestamp,
                        ])?,
                        None => {
                            builder.tuple(&[trace, tracee, operation_atom, message, timestamp])?
                        }
                    }
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSendTracePlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentSendTracePlanPreparationFailure::Fatal(self)),
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(root_count).is_err() {
            return Err(ResidentSendTracePlanPreparationFailure::Retry(self));
        }
        let Self {
            message,
            tracee,
            target: recipe_target,
            operation,
            timestamp,
        } = self;
        roots.push(message);
        if let ResidentSendTraceRecipeTarget::Owned(target) = recipe_target {
            roots.push(target);
        }
        Ok((roots, plan, tracee, target, operation, timestamp))
    }

    fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        tracee: dreamvm_term::Pid,
        target: Option<ResidentSendTraceTarget>,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut roots = roots.into_iter();
        let message = roots
            .next()
            .expect("one send trace retains its message root");
        let target = match target {
            Some(target) => ResidentSendTraceRecipeTarget::Rootless(target),
            None if operation == ResidentSendTraceOperation::Receive => {
                ResidentSendTraceRecipeTarget::None
            }
            None => ResidentSendTraceRecipeTarget::Owned(
                roots
                    .next()
                    .expect("one authored send trace retains its target root"),
            ),
        };
        debug_assert!(roots.next().is_none());
        Self {
            message,
            tracee,
            target,
            operation,
            timestamp,
        }
    }
}

type ResidentSeqTraceSendPreparedParts = (
    Vec<OwnedTerm>,
    PreparedTermBuildPlan,
    i64,
    i64,
    dreamvm_term::Pid,
    ResidentSeqTraceSendReceiver,
    dreamvm_trace::message::TraceTimestampSnapshot,
);

impl ResidentSeqTraceSendRecipe {
    /// Keep the token's immutable reset stamp through event retries.
    #[doc(hidden)]
    pub fn with_generation(mut self, generation: Option<crate::SeqTraceGenerationStamp>) -> Self {
        self.generation = generation;
        self
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        message: OwnedTerm,
        label: OwnedTerm,
        last_count: i64,
        serial: i64,
        sender: dreamvm_term::Pid,
        receiver: ResidentSeqTraceSendReceiver,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    fn into_prepared_parts(
        self,
    ) -> Result<ResidentSeqTraceSendPreparedParts, ResidentSeqTraceSendPlanPreparationFailure> {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let sender = self.sender.clone();
        let receiver = self.receiver.clone();
        let last_count = self.last_count;
        let serial = self.serial;
        let timestamp = self.timestamp;
        let plan = match PreparedTermBuildPlan::build(2, move |builder, roots| {
            let seq_trace = builder.atom(erly_symbols::Atom::known("seq_trace"))?;
            let label = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let send = builder.atom(erly_symbols::Atom::known("send"))?;
            let last_count = builder.signed_integer(last_count)?;
            let serial = builder.signed_integer(serial)?;
            let counters = builder.tuple(&[last_count, serial])?;
            let sender = builder.pid(sender)?;
            let receiver = match receiver {
                ResidentSeqTraceSendReceiver::Pid(pid) => builder.pid(pid)?,
                ResidentSeqTraceSendReceiver::Alias(alias) => builder.reference(alias)?,
                ResidentSeqTraceSendReceiver::Port(port) => builder.port(port)?,
                ResidentSeqTraceSendReceiver::RegisteredAtNode { name, node } => {
                    let name = builder.atom(name)?;
                    let node = builder.atom(node)?;
                    builder.tuple(&[name, node])?
                }
            };
            let message = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let info = builder.tuple(&[send, counters, sender, receiver, message])?;
            let event = match timestamp {
                TraceTimestampSnapshot::None => builder.tuple(&[seq_trace, label, info])?,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSeqTraceSendPlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentSeqTraceSendPlanPreparationFailure::Fatal(self)),
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(2).is_err() {
            return Err(ResidentSeqTraceSendPlanPreparationFailure::Retry(self));
        }
        roots.push(self.message);
        roots.push(self.label);
        Ok((
            roots,
            plan,
            self.last_count,
            self.serial,
            self.sender,
            self.receiver,
            self.timestamp,
        ))
    }

    fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        last_count: i64,
        serial: i64,
        sender: dreamvm_term::Pid,
        receiver: ResidentSeqTraceSendReceiver,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut roots = roots.into_iter();
        let message = roots
            .next()
            .expect("one seq SEND trace retains its message root");
        let label = roots
            .next()
            .expect("one seq SEND trace retains its label root");
        debug_assert!(roots.next().is_none());
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
        }
    }
}

/// Failure to seal one selected ordinary send-trace recipe.
#[doc(hidden)]
pub struct ResidentSendTraceRecipeFailure {
    recipe: ResidentSendTraceRecipe,
}

impl ResidentSendTraceRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentSendTraceRecipe {
        self.recipe
    }
}

enum ResidentSendTracePublicationPreparationFailure {
    Retry(ResidentSendTraceRecipe),
    Fatal(ResidentSendTraceRecipe),
}

/// Failure to seal one selected sequential SEND recipe.
#[doc(hidden)]
pub struct ResidentSeqTraceSendRecipeFailure {
    recipe: ResidentSeqTraceSendRecipe,
}

impl ResidentSeqTraceSendRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentSeqTraceSendRecipe {
        self.recipe
    }
}

enum ResidentSeqTraceSendPublicationPreparationFailure {
    Retry(ResidentSeqTraceSendRecipe),
    Fatal(ResidentSeqTraceSendRecipe),
}

impl std::fmt::Debug for ResidentSeqTraceReceiveRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSeqTraceReceiveRecipe")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Failure to seal one selected sequential-trace receive recipe.
#[doc(hidden)]
pub struct ResidentSeqTraceReceiveRecipeFailure {
    recipe: ResidentSeqTraceReceiveRecipe,
}

enum ResidentSeqTraceReceivePlanPreparationFailure {
    Retry(ResidentSeqTraceReceiveRecipe),
    Fatal(ResidentSeqTraceReceiveRecipe),
}

enum ResidentSeqTraceReceivePublicationPreparationFailure {
    Retry(ResidentSeqTraceReceiveRecipe),
    Fatal(ResidentSeqTraceReceiveRecipe),
}

impl ResidentSeqTraceReceiveRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentSeqTraceReceiveRecipe {
        self.recipe
    }
}

type ResidentSeqTraceReceivePreparedParts = (
    Vec<OwnedTerm>,
    PreparedTermBuildPlan,
    i64,
    i64,
    Option<dreamvm_term::Pid>,
    ResidentSeqTraceEventTarget,
    dreamvm_trace::message::TraceTimestampSnapshot,
);

impl ResidentSeqTraceReceiveRecipe {
    /// Keep the token's immutable reset stamp through event retries.
    #[doc(hidden)]
    pub fn with_generation(mut self, generation: Option<crate::SeqTraceGenerationStamp>) -> Self {
        self.generation = generation;
        self
    }

    /// Bind two selected roots to one destination-built receive event.
    #[doc(hidden)]
    pub fn new(
        message: OwnedTerm,
        label: OwnedTerm,
        last_count: i64,
        serial: i64,
        sender: Option<dreamvm_term::Pid>,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver: ResidentSeqTraceEventTarget::Receive(receiver),
            timestamp,
        }
    }

    /// Bind unrestricted message and label roots to a print event with nil receiver.
    #[doc(hidden)]
    pub fn new_print(
        message: OwnedTerm,
        label: OwnedTerm,
        last_count: i64,
        serial: i64,
        sender: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender: Some(sender),
            receiver: ResidentSeqTraceEventTarget::Print,
            timestamp,
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    fn into_prepared_parts(
        self,
    ) -> Result<ResidentSeqTraceReceivePreparedParts, ResidentSeqTraceReceivePlanPreparationFailure>
    {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let last_count = self.last_count;
        let serial = self.serial;
        let timestamp = self.timestamp;
        let plan_sender = self.sender.clone();
        let plan_receiver = self.receiver.clone();
        let plan = match PreparedTermBuildPlan::build(2, move |builder, roots| {
            let seq_trace = builder.atom(erly_symbols::Atom::known("seq_trace"))?;
            let label = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let operation = builder.atom(erly_symbols::Atom::known(match &plan_receiver {
                ResidentSeqTraceEventTarget::Receive(_) => "receive",
                ResidentSeqTraceEventTarget::Print => "print",
            }))?;
            let last_count = builder.signed_integer(last_count)?;
            let serial = builder.signed_integer(serial)?;
            let counters = builder.tuple(&[last_count, serial])?;
            let sender = match plan_sender {
                Some(sender) => builder.pid(sender)?,
                None => builder.atom(erly_symbols::Atom::known("undefined"))?,
            };
            let receiver = match plan_receiver {
                ResidentSeqTraceEventTarget::Receive(receiver) => builder.pid(receiver)?,
                ResidentSeqTraceEventTarget::Print => builder.nil()?,
            };
            let message = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let info = builder.tuple(&[operation, counters, sender, receiver, message])?;
            let event = match timestamp {
                TraceTimestampSnapshot::None => builder.tuple(&[seq_trace, label, info])?,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSeqTraceReceivePlanPreparationFailure::Retry(self));
            }
            Err(_) => {
                return Err(ResidentSeqTraceReceivePlanPreparationFailure::Fatal(self));
            }
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(2).is_err() {
            return Err(ResidentSeqTraceReceivePlanPreparationFailure::Retry(self));
        }
        roots.push(self.message);
        roots.push(self.label);
        Ok((
            roots,
            plan,
            self.last_count,
            self.serial,
            self.sender,
            self.receiver,
            self.timestamp,
        ))
    }

    fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        last_count: i64,
        serial: i64,
        sender: Option<dreamvm_term::Pid>,
        receiver: ResidentSeqTraceEventTarget,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut roots = roots.into_iter();
        let message = roots
            .next()
            .expect("one receive trace retains its message root");
        let label = roots
            .next()
            .expect("one receive trace retains its label root");
        debug_assert!(roots.next().is_none());
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
        }
    }
}

impl std::fmt::Debug for ResidentCallTraceRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentCallTraceRecipe")
            .field("tracee", &self.tracee)
            .field("kind", &self.kind)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

/// Failure to seal one selected call-trace recipe.
#[doc(hidden)]
pub struct ResidentCallTraceRecipeFailure {
    recipe: ResidentCallTraceRecipe,
}

enum ResidentCallTracePlanPreparationFailure {
    Retry(ResidentCallTraceRecipe),
    Fatal(ResidentCallTraceRecipe),
}

enum ResidentCallTracePublicationPreparationFailure {
    Retry(ResidentCallTraceRecipe),
    Fatal(ResidentCallTraceRecipe),
}

impl ResidentCallTraceRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentCallTraceRecipe {
        self.recipe
    }
}

impl ResidentCallTraceRecipe {
    /// Select the event clock at an unpublished process-tracer delivery attempt.
    ///
    /// The scheduler retains the captured timestamp mode and exact recipe on
    /// refusal. A committed event never passes this boundary again.
    #[doc(hidden)]
    pub fn select_timestamp(&mut self, timestamp: dreamvm_trace::message::TraceTimestampSnapshot) {
        self.timestamp = timestamp;
    }

    /// Exact process identity used by the selected tracer destination check.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_tracee(&self) -> Option<&dreamvm_term::Pid> {
        match &self.tracee {
            ResidentTraceIdentity::Process(pid) => Some(pid),
            ResidentTraceIdentity::Port(_) => None,
        }
    }

    /// Exact Port subject used by the built-in tracer self check.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_tracee(&self) -> Option<&dreamvm_term::Port> {
        match &self.tracee {
            ResidentTraceIdentity::Process(_) => None,
            ResidentTraceIdentity::Port(port) => Some(port),
        }
    }

    /// Consume the exact event for the existing source-free IP port encoder.
    #[doc(hidden)]
    pub fn into_selected_port_parts(self) -> ResidentTracePortParts {
        match self.kind {
            ResidentCallTraceRecipeKind::PortSchedule {
                operation,
                location,
            } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port scheduling retains its exact subject");
                };
                ResidentTracePortParts::PortSchedule {
                    tracee,
                    operation,
                    location,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortProcessEvent {
                    tracee,
                    operation,
                    peer,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortNameEvent { operation, name } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortNameEvent {
                    tracee,
                    operation,
                    name,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortSendConnected { receiver } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port SEND retains its original subject")
                };
                ResidentTracePortParts::PortSendConnected {
                    tracee,
                    receiver,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortSendMessage {
                receiver,
                message,
                recipient_exists,
            } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port SEND retains its original subject")
                };
                ResidentTracePortParts::PortSendMessage {
                    tracee,
                    receiver,
                    message,
                    recipient_exists,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortSendClosed { receiver } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port SEND retains its original subject")
                };
                ResidentTracePortParts::PortSendClosed {
                    tracee,
                    receiver,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortOpen { owner, driver_name } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortOpen {
                    tracee,
                    owner,
                    driver_name,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortClosed { reason } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortClosed {
                    tracee,
                    reason,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortReceive { message } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortReceive {
                    tracee,
                    message,
                    timestamp: self.timestamp,
                }
            }

            ResidentCallTraceRecipeKind::GarbageCollection { major, start, info } => {
                ResidentTracePortParts::GarbageCollection {
                    tracee: self.tracee.into_process(),
                    major,
                    start,
                    info,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::Schedule {
                operation,
                mfa,
                scheduler_id,
            } => ResidentTracePortParts::Schedule {
                tracee: self.tracee.into_process(),
                operation,
                mfa,
                scheduler_id,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Call {
                module,
                function,
                arity,
                arguments,
                result,
            } => ResidentTracePortParts::Call {
                tracee: self.tracee.into_process(),
                module,
                function,
                arity,
                arguments,
                result,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value,
            } => match value {
                Some(value) => ResidentTracePortParts::ReturnFrom {
                    tracee: self.tracee.into_process(),
                    module,
                    function,
                    arity,
                    value,
                    timestamp: self.timestamp,
                },
                None => ResidentTracePortParts::ReturnTo {
                    tracee: self.tracee.into_process(),
                    module,
                    function,
                    arity,
                    timestamp: self.timestamp,
                },
            },
            ResidentCallTraceRecipeKind::ExceptionFrom {
                module,
                function,
                arity,
                class,
                value,
            } => ResidentTracePortParts::ExceptionFrom {
                tracee: self.tracee.into_process(),
                module,
                function,
                arity,
                class,
                value,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Name { name, registered } => {
                ResidentTracePortParts::Name {
                    tracee: self.tracee.into_process(),
                    name,
                    registered,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::Spawn {
                spawned,
                child,
                module,
                function,
                arguments,
            } => ResidentTracePortParts::Spawn {
                spawned,
                tracee: self.tracee.into_process(),
                child,
                module,
                function,
                arguments,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Relationship { operation, target } => {
                ResidentTracePortParts::Relationship {
                    tracee: self.tracee.into_process(),
                    operation,
                    target,
                    timestamp: self.timestamp,
                }
            }
        }
    }

    /// Retain one exact Port relationship event without creating a term graph.
    #[doc(hidden)]
    pub fn port_process_event(
        port: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(port),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer },
        }
    }

    /// Retain the actual Port scheduler entry/exit observation without graph roles.
    #[doc(hidden)]
    pub fn port_schedule(
        port: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(port),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSchedule {
                operation,
                location,
            },
        }
    }

    /// Retain one exact Port registration event without creating a term graph.
    #[doc(hidden)]
    pub fn port_name_event(
        port: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(port),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortNameEvent { operation, name },
        }
    }

    /// Freeze the original connected acknowledgement's Port and receiver.
    #[doc(hidden)]
    pub fn port_send_connected(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSendConnected { receiver },
        }
    }

    /// Retain the original Port, receiver and exact message for one SEND event.
    #[doc(hidden)]
    pub fn port_send_message(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self::port_send_message_with_recipient(tracee, receiver, message, true, timestamp)
    }

    /// Retain the exact recipient lookup result for one Port SEND event.
    #[doc(hidden)]
    pub fn port_send_message_with_recipient(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        recipient_exists: bool,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSendMessage {
                receiver,
                message,
                recipient_exists,
            },
        }
    }

    /// Freeze the original close acknowledgement's Port and receiver.
    #[doc(hidden)]
    pub fn port_send_closed(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSendClosed { receiver },
        }
    }

    /// Freeze the canonical Port, creator, and driver atom for one open event.
    #[doc(hidden)]
    pub fn port_open(
        tracee: dreamvm_term::Port,
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortOpen { owner, driver_name },
        }
    }

    /// Retain the exact detached reason for one canonical Port closed event.
    #[doc(hidden)]
    pub fn port_closed(
        tracee: dreamvm_term::Port,
        reason: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortClosed { reason },
        }
    }

    /// Retain the original callback input for one canonical Port RECEIVE event.
    #[doc(hidden)]
    pub fn port_receive(
        tracee: dreamvm_term::Port,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortReceive { message },
        }
    }

    /// Retain the exact detached argument list for one published local child.
    #[doc(hidden)]
    pub fn spawn_event(
        tracee: dreamvm_term::Pid,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let spawned = false;
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Spawn {
                spawned,
                child,
                module,
                function,
                arguments,
            },
        }
    }

    /// Retain the exact MFA for the child's selected `spawned` event.
    #[doc(hidden)]
    pub fn spawned_event(
        tracee: dreamvm_term::Pid,
        parent: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut recipe = Self::spawn_event(tracee, parent, module, function, arguments, timestamp);
        let ResidentCallTraceRecipeKind::Spawn { spawned, .. } = &mut recipe.kind else {
            unreachable!("the spawn constructor retains its exact recipe kind")
        };
        *spawned = true;
        recipe
    }

    /// Freeze one collection edge without retaining source process words.
    #[doc(hidden)]
    pub fn garbage_collection(
        tracee: dreamvm_term::Pid,
        major: bool,
        start: bool,
        info: ResidentGcTraceInfo,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::GarbageCollection { major, start, info },
        }
    }

    /// Retain a source-free scheduler context event for destination-owned publication.
    #[doc(hidden)]
    pub fn schedule_event(
        tracee: dreamvm_term::Pid,
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Schedule {
                operation,
                mfa,
                scheduler_id,
            },
        }
    }

    /// Retain one detached return value for an exact frozen call route.
    #[doc(hidden)]
    pub fn return_from(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value: Some(value),
            },
        }
    }

    /// Freeze the actual caller MFA for one selected return-to event.
    #[doc(hidden)]
    pub fn return_to(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value: None,
            },
        }
    }

    /// Freeze the exact peer or authored argument for an OTP process event.
    #[doc(hidden)]
    pub fn relationship_event(
        tracee: dreamvm_term::Pid,
        operation: ResidentRelationshipTraceOperation,
        target: ResidentRelationshipTraceTarget,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Relationship { operation, target },
        }
    }

    /// Freeze one selected arity-only call event.
    #[doc(hidden)]
    pub fn new(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Call {
                module,
                function,
                arity,
                arguments: None,
                result: None,
            },
        }
    }

    /// Retain the exact observed argument list and optional match-spec result.
    /// Both roles use canonical owned fragments and survive route retries.
    #[doc(hidden)]
    pub fn with_call_payload(
        mut self,
        arguments: Option<OwnedTerm>,
        result: Option<OwnedTerm>,
    ) -> Self {
        let ResidentCallTraceRecipeKind::Call {
            arguments: destination_arguments,
            result: destination_result,
            ..
        } = &mut self.kind
        else {
            panic!("only call recipes admit call payloads");
        };
        assert!(destination_arguments.is_none() && destination_result.is_none());
        *destination_arguments = arguments;
        *destination_result = result;
        self
    }

    /// Freeze one rootless registration event on the process gaining or losing its name.
    #[doc(hidden)]
    pub fn name_event(
        tracee: dreamvm_term::Pid,
        name: erly_symbols::Atom,
        registered: bool,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Name { name, registered },
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            ResidentTraceIdentity,
            dreamvm_trace::message::TraceTimestampSnapshot,
            ResidentCallTraceShape,
        ),
        ResidentCallTracePlanPreparationFailure,
    > {
        use dreamvm_trace::message::TraceTimestampSnapshot;
        let timestamp = self.timestamp;
        let shape = match &self.kind {
            ResidentCallTraceRecipeKind::PortSchedule {
                operation,
                location,
            } => ResidentCallTraceShape::PortSchedule {
                operation: operation.clone(),
                location: location.clone(),
            },
            ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer } => {
                ResidentCallTraceShape::PortProcessEvent {
                    operation: operation.clone(),
                    peer: peer.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortNameEvent { operation, name } => {
                ResidentCallTraceShape::PortNameEvent {
                    operation: operation.clone(),
                    name: name.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortSendConnected { receiver } => {
                ResidentCallTraceShape::PortSendConnected {
                    receiver: receiver.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortSendClosed { receiver } => {
                ResidentCallTraceShape::PortSendClosed {
                    receiver: receiver.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortOpen { owner, driver_name } => {
                ResidentCallTraceShape::PortOpen {
                    owner: owner.clone(),
                    driver_name: driver_name.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortSendMessage {
                receiver,
                recipient_exists,
                ..
            } => ResidentCallTraceShape::PortSendMessage {
                receiver: receiver.clone(),
                recipient_exists: *recipient_exists,
            },
            ResidentCallTraceRecipeKind::PortReceive { .. } => ResidentCallTraceShape::PortReceive,
            ResidentCallTraceRecipeKind::PortClosed { .. } => ResidentCallTraceShape::PortClosed,
            ResidentCallTraceRecipeKind::GarbageCollection { major, start, info } => {
                ResidentCallTraceShape::GarbageCollection {
                    major: *major,
                    start: *start,
                    info: *info,
                }
            }
            ResidentCallTraceRecipeKind::Schedule {
                operation,
                mfa,
                scheduler_id,
            } => ResidentCallTraceShape::Schedule {
                operation: *operation,
                mfa: mfa.clone(),
                scheduler_id: *scheduler_id,
            },
            ResidentCallTraceRecipeKind::Call {
                module,
                function,
                arity,
                arguments,
                result,
            } => ResidentCallTraceShape::Call {
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                arguments: arguments.is_some(),
                result: result.is_some(),
            },
            ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value,
            } => ResidentCallTraceShape::Return {
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                value: value.is_some(),
            },
            ResidentCallTraceRecipeKind::ExceptionFrom {
                module,
                function,
                arity,
                class,
                ..
            } => ResidentCallTraceShape::ExceptionFrom {
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                class: *class,
            },
            ResidentCallTraceRecipeKind::Name { name, registered } => {
                ResidentCallTraceShape::Name {
                    name: name.clone(),
                    registered: *registered,
                }
            }
            ResidentCallTraceRecipeKind::Spawn {
                spawned,
                child,
                module,
                function,
                ..
            } => ResidentCallTraceShape::Spawn {
                spawned: *spawned,
                child: child.clone(),
                module: module.clone(),
                function: function.clone(),
            },
            ResidentCallTraceRecipeKind::Relationship { operation, target } => {
                ResidentCallTraceShape::Relationship {
                    operation: *operation,
                    target: match target {
                        ResidentRelationshipTraceTarget::Pid(pid) => Some(pid.clone()),
                        ResidentRelationshipTraceTarget::Owned(_) => None,
                    },
                }
            }
        };
        let plan_tracee = self.tracee.clone();
        let plan_shape = shape.clone();
        let root_count = match &shape {
            ResidentCallTraceShape::Call {
                arguments, result, ..
            } => usize::from(*arguments) + usize::from(*result),
            ResidentCallTraceShape::Spawn { .. }
            | ResidentCallTraceShape::Return { value: true, .. }
            | ResidentCallTraceShape::ExceptionFrom { .. }
            | ResidentCallTraceShape::Relationship { target: None, .. }
            | ResidentCallTraceShape::PortClosed
            | ResidentCallTraceShape::PortReceive
            | ResidentCallTraceShape::PortSendMessage { .. } => 1,
            _ => 0,
        };
        let plan = match PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let tag = builder.atom(erly_symbols::Atom::known(
                if matches!(timestamp, TraceTimestampSnapshot::None) {
                    "trace"
                } else {
                    "trace_ts"
                },
            ))?;
            let tracee = match plan_tracee {
                ResidentTraceIdentity::Process(pid) => builder.pid(pid)?,
                ResidentTraceIdentity::Port(port) => builder.port(port)?,
            };
            let operation = builder.atom(erly_symbols::Atom::known(match &plan_shape {
                ResidentCallTraceShape::PortProcessEvent { operation, .. }
                | ResidentCallTraceShape::PortNameEvent { operation, .. }
                | ResidentCallTraceShape::PortSchedule { operation, .. } => operation.as_str(),
                ResidentCallTraceShape::PortSendConnected { .. }
                | ResidentCallTraceShape::PortSendClosed { .. } => "send",
                ResidentCallTraceShape::PortSendMessage {
                    recipient_exists, ..
                } => {
                    if *recipient_exists {
                        "send"
                    } else {
                        "send_to_non_existing_process"
                    }
                }
                ResidentCallTraceShape::PortOpen { .. } => "open",
                ResidentCallTraceShape::PortClosed => "closed",
                ResidentCallTraceShape::PortReceive => "receive",
                ResidentCallTraceShape::GarbageCollection { major, start, .. } => {
                    match (*major, *start) {
                        (true, true) => "gc_major_start",
                        (true, false) => "gc_major_end",
                        (false, true) => "gc_minor_start",
                        (false, false) => "gc_minor_end",
                    }
                }
                ResidentCallTraceShape::Schedule { operation, .. } => operation.atom_name(),
                ResidentCallTraceShape::Spawn { spawned, .. } => {
                    if *spawned {
                        "spawned"
                    } else {
                        "spawn"
                    }
                }
                ResidentCallTraceShape::Call { .. } => "call",
                ResidentCallTraceShape::Return { value, .. } => {
                    if *value {
                        "return_from"
                    } else {
                        "return_to"
                    }
                }
                ResidentCallTraceShape::ExceptionFrom { .. } => "exception_from",
                ResidentCallTraceShape::Name {
                    registered: true, ..
                } => "register",
                ResidentCallTraceShape::Name {
                    registered: false, ..
                } => "unregister",
                ResidentCallTraceShape::Relationship { operation, .. } => operation.atom_name(),
            }))?;
            if roots.len() != root_count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let data = match &plan_shape {
                ResidentCallTraceShape::PortProcessEvent { peer, .. } => {
                    builder.pid(peer.clone())?
                }
                ResidentCallTraceShape::PortSchedule { location, .. } => match location {
                    ResidentPortScheduleWhere::Operation(operation) => {
                        builder.atom(operation.clone())?
                    }
                    ResidentPortScheduleWhere::Queued => builder.small(0)?,
                },
                ResidentCallTraceShape::PortNameEvent { name, .. } => builder.atom(name.clone())?,
                ResidentCallTraceShape::PortSendConnected { .. } => {
                    let connected = builder.atom(erly_symbols::Atom::known("connected"))?;
                    builder.tuple(&[tracee, connected])?
                }
                ResidentCallTraceShape::PortSendClosed { .. } => {
                    builder.atom(erly_symbols::Atom::known("closed"))?
                }
                ResidentCallTraceShape::PortOpen { owner, .. } => builder.pid(owner.clone())?,
                ResidentCallTraceShape::PortClosed
                | ResidentCallTraceShape::PortReceive
                | ResidentCallTraceShape::PortSendMessage { .. } => builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                ResidentCallTraceShape::Spawn { child, .. } => builder.pid(child.clone())?,
                ResidentCallTraceShape::GarbageCollection { info, .. } => {
                    let mut list = builder.nil()?;
                    for (key, value) in ResidentGcTraceInfo::KEYS.into_iter().zip(info.values).rev()
                    {
                        let key = builder.atom(erly_symbols::Atom::known(key))?;
                        let value = builder.unsigned_integer(value as u64)?;
                        let pair = builder.tuple(&[key, value])?;
                        list = builder.cons(pair, list)?;
                    }
                    list
                }
                ResidentCallTraceShape::Schedule { mfa, .. } => match mfa {
                    Some((module, function, arity)) => {
                        let module = builder.atom(module.clone())?;
                        let function = builder.atom(function.clone())?;
                        let arity = builder.unsigned_integer(u64::from(*arity))?;
                        builder.tuple(&[module, function, arity])?
                    }
                    None => builder.small(0)?,
                },
                ResidentCallTraceShape::Call {
                    module,
                    function,
                    arity,
                    arguments,
                    ..
                } => {
                    let module = builder.atom(module.clone())?;
                    let function = builder.atom(function.clone())?;
                    let arguments = if *arguments {
                        builder.existing(
                            roots
                                .first()
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?
                    } else {
                        builder.unsigned_integer(u64::from(*arity))?
                    };
                    builder.tuple(&[module, function, arguments])?
                }
                ResidentCallTraceShape::Return {
                    module,
                    function,
                    arity,
                    ..
                }
                | ResidentCallTraceShape::ExceptionFrom {
                    module,
                    function,
                    arity,
                    ..
                } => {
                    let module = builder.atom(module.clone())?;
                    let function = builder.atom(function.clone())?;
                    let arity = builder.unsigned_integer(u64::from(*arity))?;
                    builder.tuple(&[module, function, arity])?
                }
                ResidentCallTraceShape::Name { name, .. } => builder.atom(name.clone())?,
                ResidentCallTraceShape::Relationship { target, .. } => match target {
                    Some(pid) => builder.pid(pid.clone())?,
                    None => builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                },
            };
            let payload = if let ResidentCallTraceShape::PortSendConnected { receiver }
            | ResidentCallTraceShape::PortSendClosed { receiver }
            | ResidentCallTraceShape::PortSendMessage { receiver, .. } =
                &plan_shape
            {
                Some(builder.pid(receiver.clone())?)
            } else if let ResidentCallTraceShape::PortOpen { driver_name, .. } = &plan_shape {
                Some(builder.atom(driver_name.clone())?)
            } else if let ResidentCallTraceShape::Spawn {
                module, function, ..
            } = &plan_shape
            {
                let module = builder.atom(module.clone())?;
                let function = builder.atom(function.clone())?;
                let arguments = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                Some(builder.tuple(&[module, function, arguments])?)
            } else if let ResidentCallTraceShape::ExceptionFrom { class, .. } = plan_shape {
                let class = builder.atom(erly_symbols::Atom::known(class.as_str()))?;
                let value = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                Some(builder.tuple(&[class, value])?)
            } else if matches!(
                &plan_shape,
                ResidentCallTraceShape::Return { value: true, .. }
            ) {
                Some(
                    builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                )
            } else if let ResidentCallTraceShape::Call {
                arguments,
                result: true,
                ..
            } = &plan_shape
            {
                Some(
                    builder.existing(
                        roots
                            .get(usize::from(*arguments))
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                )
            } else if let ResidentCallTraceShape::Schedule {
                scheduler_id: Some(id),
                ..
            } = &plan_shape
            {
                Some(builder.unsigned_integer(u64::from(*id))?)
            } else {
                None
            };
            let event =
                match timestamp {
                    TraceTimestampSnapshot::None => match payload {
                        Some(payload) => builder.tuple(&[tag, tracee, operation, data, payload])?,
                        None => builder.tuple(&[tag, tracee, operation, data])?,
                    },
                    TraceTimestampSnapshot::Now {
                        mega_seconds,
                        seconds,
                        microseconds,
                    } => {
                        let mega_seconds = builder.signed_integer(mega_seconds)?;
                        let seconds = builder.signed_integer(seconds)?;
                        let microseconds = builder.signed_integer(microseconds)?;
                        let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                        match payload {
                            Some(payload) => builder
                                .tuple(&[tag, tracee, operation, data, payload, timestamp])?,
                            None => builder.tuple(&[tag, tracee, operation, data, timestamp])?,
                        }
                    }
                    TraceTimestampSnapshot::Monotonic(time) => {
                        let timestamp = builder.signed_integer(time)?;
                        match payload {
                            Some(payload) => builder
                                .tuple(&[tag, tracee, operation, data, payload, timestamp])?,
                            None => builder.tuple(&[tag, tracee, operation, data, timestamp])?,
                        }
                    }
                    TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                        let time = builder.signed_integer(time)?;
                        let unique = builder.signed_integer(unique)?;
                        let timestamp = builder.tuple(&[time, unique])?;
                        match payload {
                            Some(payload) => builder
                                .tuple(&[tag, tracee, operation, data, payload, timestamp])?,
                            None => builder.tuple(&[tag, tracee, operation, data, timestamp])?,
                        }
                    }
                };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentCallTracePlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentCallTracePlanPreparationFailure::Fatal(self)),
        };
        let mut roots = Vec::new();
        if root_count != 0 && roots.try_reserve_exact(root_count).is_err() {
            return Err(ResidentCallTracePlanPreparationFailure::Retry(self));
        }
        match self.kind {
            ResidentCallTraceRecipeKind::PortReceive { message }
            | ResidentCallTraceRecipeKind::PortSendMessage { message, .. } => roots.push(message),
            ResidentCallTraceRecipeKind::PortClosed { reason } => roots.push(reason),
            ResidentCallTraceRecipeKind::Spawn { arguments, .. } => roots.push(arguments),
            ResidentCallTraceRecipeKind::Call {
                arguments, result, ..
            } => {
                roots.extend(arguments);
                roots.extend(result);
            }
            ResidentCallTraceRecipeKind::Return { value, .. } => roots.extend(value),
            ResidentCallTraceRecipeKind::ExceptionFrom { value, .. } => roots.push(value),
            ResidentCallTraceRecipeKind::Relationship {
                target: ResidentRelationshipTraceTarget::Owned(value),
                ..
            } => roots.push(value),
            _ => {}
        }
        Ok((roots, plan, self.tracee, timestamp, shape))
    }

    fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        tracee: ResidentTraceIdentity,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
        shape: ResidentCallTraceShape,
    ) -> Self {
        let kind = match shape {
            ResidentCallTraceShape::PortProcessEvent { operation, peer } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer }
            }
            ResidentCallTraceShape::PortSchedule {
                operation,
                location,
            } => {
                assert!(roots.is_empty(), "Port scheduling retains no graph role");
                ResidentCallTraceRecipeKind::PortSchedule {
                    operation,
                    location,
                }
            }
            ResidentCallTraceShape::PortNameEvent { operation, name } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortNameEvent { operation, name }
            }
            ResidentCallTraceShape::PortSendConnected { receiver } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortSendConnected { receiver }
            }
            ResidentCallTraceShape::PortSendClosed { receiver } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortSendClosed { receiver }
            }
            ResidentCallTraceShape::PortOpen { owner, driver_name } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortOpen { owner, driver_name }
            }
            ResidentCallTraceShape::PortClosed => {
                let mut roots = roots.into_iter();
                let reason = roots.next().expect("one Port closed reason is retained");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::PortClosed { reason }
            }
            ResidentCallTraceShape::PortSendMessage {
                receiver,
                recipient_exists,
            } => {
                let mut roots = roots.into_iter();
                let message = roots.next().expect("one exact Port SEND message");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::PortSendMessage {
                    receiver,
                    message,
                    recipient_exists,
                }
            }
            ResidentCallTraceShape::PortReceive => {
                let mut roots = roots.into_iter();
                let message = roots
                    .next()
                    .expect("one Port receive input message is retained");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::PortReceive { message }
            }
            ResidentCallTraceShape::Spawn {
                spawned,
                child,
                module,
                function,
            } => {
                let mut roots = roots.into_iter();
                let arguments = roots.next().expect("one spawn argument list is retained");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::Spawn {
                    spawned,
                    child,
                    module,
                    function,
                    arguments,
                }
            }
            ResidentCallTraceShape::GarbageCollection { major, start, info } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::GarbageCollection { major, start, info }
            }
            ResidentCallTraceShape::Schedule {
                operation,
                mfa,
                scheduler_id,
            } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::Schedule {
                    operation,
                    mfa,
                    scheduler_id,
                }
            }
            ResidentCallTraceShape::Call {
                module,
                function,
                arity,
                arguments,
                result,
            } => {
                let mut roots = roots.into_iter();
                let arguments =
                    arguments.then(|| roots.next().expect("one call argument root is retained"));
                let result =
                    result.then(|| roots.next().expect("one call result root is retained"));
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::Call {
                    module,
                    function,
                    arity,
                    arguments,
                    result,
                }
            }
            ResidentCallTraceShape::Return {
                module,
                function,
                arity,
                value,
            } => {
                let mut roots = roots.into_iter();
                let value = value.then(|| roots.next().expect("one return value root is retained"));
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::Return {
                    module,
                    function,
                    arity,
                    value,
                }
            }
            ResidentCallTraceShape::ExceptionFrom {
                module,
                function,
                arity,
                class,
            } => {
                let mut roots = roots.into_iter();
                let value = roots
                    .next()
                    .expect("one exception-from event retains its value root");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::ExceptionFrom {
                    module,
                    function,
                    arity,
                    class,
                    value,
                }
            }
            ResidentCallTraceShape::Name { name, registered } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::Name { name, registered }
            }
            ResidentCallTraceShape::Relationship { operation, target } => {
                let target = match target {
                    Some(pid) => {
                        debug_assert!(roots.is_empty());
                        ResidentRelationshipTraceTarget::Pid(pid)
                    }
                    None => {
                        let mut roots = roots.into_iter();
                        let target = roots.next().expect("one authored relationship trace role");
                        debug_assert!(roots.next().is_none());
                        ResidentRelationshipTraceTarget::Owned(target)
                    }
                };
                ResidentCallTraceRecipeKind::Relationship { operation, target }
            }
        };
        Self {
            tracee,
            timestamp,
            kind,
        }
    }
}

impl ResidentExceptionFromTraceRecipe {
    /// Select the clock for the same unpublished exception event.
    #[doc(hidden)]
    pub fn select_timestamp(&mut self, timestamp: dreamvm_trace::message::TraceTimestampSnapshot) {
        self.inner.select_timestamp(timestamp);
    }

    /// Consume the exact exception source for a source-free IP port encoder.
    #[doc(hidden)]
    pub fn into_selected_port_parts(self) -> ResidentTracePortParts {
        self.inner.into_selected_port_parts()
    }

    /// Freeze one selected exception event and its exact reason owner.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            inner: ResidentCallTraceRecipe {
                tracee: ResidentTraceIdentity::Process(tracee),
                timestamp,
                kind: ResidentCallTraceRecipeKind::ExceptionFrom {
                    module,
                    function,
                    arity,
                    class,
                    value,
                },
            },
        }
    }

    pub(crate) fn into_call_trace(self) -> ResidentCallTraceRecipe {
        self.inner
    }

    pub(crate) fn from_call_trace(inner: ResidentCallTraceRecipe) -> Self {
        debug_assert!(matches!(
            inner.kind,
            ResidentCallTraceRecipeKind::ExceptionFrom { .. }
        ));
        Self { inner }
    }
}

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
#[doc(hidden)]
pub struct ResidentExitTraceRecipeFailure {
    reason: OwnedTerm,
}

enum ResidentExitTracePlanPreparationFailure {
    Retry(ResidentExitTraceRecipe),
    Fatal(ResidentExitTraceRecipe),
}

enum ResidentExitTracePublicationPreparationFailure {
    Retry(ResidentExitTraceRecipe),
    Fatal(ResidentExitTraceRecipe),
}

impl ResidentExitTraceRecipeFailure {
    /// Recover the exact unconsumed trace reason.
    #[doc(hidden)]
    pub fn into_reason(self) -> OwnedTerm {
        self.reason
    }
}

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

        let timestamp = self.timestamp;
        let plan_tracee = self.tracee.clone();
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
        Ok((reasons, plan, self.tracee, timestamp))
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

impl std::fmt::Debug for ResidentSystemTaskReplyRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::SystemTask { .. } => "SystemTaskReply",
            Self::SuspensionTag { .. } => "SuspensionTagReply",
            Self::ProcessFlag { .. } => "ProcessFlagReply",
        })
    }
}

/// Failure to prebuild one selected system-task reply recipe.
#[doc(hidden)]
pub struct ResidentSystemTaskReplyRecipeFailure {
    request_id: OwnedTerm,
}

enum ResidentSystemTaskReplyPlanPreparationFailure {
    Retry(ResidentSystemTaskReplyRecipe),
    Fatal(ResidentSystemTaskReplyRecipe),
}

enum ResidentSystemTaskReplyPublicationPreparationFailure {
    Retry(ResidentSystemTaskReplyRecipe),
    Fatal(ResidentSystemTaskReplyRecipe),
}

impl ResidentSystemTaskReplyRecipeFailure {
    /// Recover the exact unconsumed request identifier.
    #[doc(hidden)]
    pub fn into_request_id(self) -> OwnedTerm {
        self.request_id
    }
}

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
        Ok(Self::SystemTask {
            request_id,
            tag,
            result,
        })
    }

    fn into_request_id(self) -> OwnedTerm {
        match self {
            Self::SystemTask { request_id, .. } | Self::SuspensionTag { request_id, .. } => {
                request_id
            }
            Self::ProcessFlag { .. } => {
                unreachable!("a rootless flag reply has no owned request identifier")
            }
        }
    }

    fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            erly_symbols::Atom,
            ResidentSystemTaskReplyResult,
        ),
        ResidentSystemTaskReplyPlanPreparationFailure,
    > {
        let (tag, result, roots_len) = match &self {
            Self::SystemTask { tag, result, .. } => (
                tag.clone(),
                ResidentSystemTaskReplyResult::SystemTask(*result),
                1,
            ),
            Self::SuspensionTag { status, .. } => (
                erly_symbols::Atom::known("system"),
                ResidentSystemTaskReplyResult::SuspensionTag(status.clone()),
                1,
            ),
            Self::ProcessFlag {
                reference,
                previous,
                inputs,
            } => {
                assert!(
                    inputs.is_none(),
                    "flag input retirement precedes reply materialization"
                );
                (
                    erly_symbols::Atom::known("system"),
                    ResidentSystemTaskReplyResult::ProcessFlag {
                        reference: reference.clone(),
                        previous: *previous,
                    },
                    0,
                )
            }
        };
        let plan = match PreparedTermBuildPlan::build(roots_len, |builder, roots| {
            let reply = match &result {
                ResidentSystemTaskReplyResult::ProcessFlag {
                    reference,
                    previous,
                } => {
                    let reference = builder.reference(reference.clone())?;
                    let value = match previous {
                        Some(depth) => builder.unsigned_integer(*depth as u64)?,
                        None => builder.atom(erly_symbols::Atom::known("badarg"))?,
                    };
                    builder.tuple(&[reference, value])?
                }
                ResidentSystemTaskReplyResult::SystemTask(value) => {
                    let tag = builder.atom(tag.clone())?;
                    let request_id = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let value = builder.atom(erly_symbols::Atom::known(if *value {
                        "true"
                    } else {
                        "false"
                    }))?;
                    builder.tuple(&[tag, request_id, value])?
                }
                ResidentSystemTaskReplyResult::SuspensionTag(status) => {
                    let request_id = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let value = builder.atom(status.clone())?;
                    builder.tuple(&[request_id, value])?
                }
            };
            builder.select_result(reply)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentSystemTaskReplyPlanPreparationFailure::Fatal(self)),
        };
        let mut request_ids = Vec::new();
        if request_ids.try_reserve_exact(roots_len).is_err() {
            return Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(self));
        }
        match self {
            Self::SystemTask { request_id, .. } | Self::SuspensionTag { request_id, .. } => {
                request_ids.push(request_id)
            }
            Self::ProcessFlag { .. } => {}
        }
        Ok((request_ids, plan, tag, result))
    }

    fn from_prepared_parts(
        request_id: Vec<OwnedTerm>,
        tag: erly_symbols::Atom,
        result: ResidentSystemTaskReplyResult,
    ) -> Self {
        let mut request_ids = request_id.into_iter();
        let recipe = match result {
            ResidentSystemTaskReplyResult::ProcessFlag {
                reference,
                previous,
            } => Self::ProcessFlag {
                reference,
                previous,
                inputs: None,
            },
            ResidentSystemTaskReplyResult::SystemTask(result) => Self::SystemTask {
                request_id: request_ids
                    .next()
                    .expect("one system reply retains its request identifier"),
                tag,
                result,
            },
            ResidentSystemTaskReplyResult::SuspensionTag(status) => Self::SuspensionTag {
                request_id: request_ids
                    .next()
                    .expect("one tag reply retains its request identifier"),
                status,
            },
        };
        debug_assert!(request_ids.next().is_none());
        recipe
    }
}

/// Owned roles retained by one staged resident signal.
///
/// Ordinary producers keep the one-backing cohort law. A deferred owner-exit
/// replacement is the sole exception: it combines a newly detached reason
/// with the already frozen sequential-trace label without cloning or viewing
/// either graph. Destination installation consumes that pair through the
/// guarded multi-backing import transaction.
#[derive(Debug)]
enum ResidentSignalOwnedRoots {
    Cohort(OwnedTermCohort),
    Batch(Vec<OwnedTerm>),
    ExitReasonAndTrace { reason: OwnedTerm, label: OwnedTerm },
}

#[derive(Clone, Copy, Debug)]
enum ResidentSignalExitKind {
    Normal,
    SystemLimit,
    Kill,
    Killed,
    Abnormal,
}

/// Root schema selected for one inbound distribution exit reason.
///
/// The sentinel variants carry no term owner. `Abnormal` requires the first
/// role in the accompanying purpose batch to be the exact decoded reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedInboundDistExitReasonKind {
    /// The canonical `normal` sentinel.
    Normal,
    /// The canonical `kill` sentinel.
    Kill,
    /// One arbitrary canonical reason owner.
    Abnormal,
}

#[derive(Debug)]
enum ResidentSignalRecipeKind {
    Exit {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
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
        tagged: bool,
    },
    TimeOffsetChange {
        ref_id: Ref,
        tagged: bool,
    },
    SystemTask {
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMessage {
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        token: ResidentStagedSeqTrace,
        priority: bool,
    },
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the preallocated signal target must retain its exact publication carrier without another allocation"
)]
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

#[derive(Debug)]
enum PreparedOneRootSignal {
    ExitReason {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    },
    ExitTrace {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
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
    TimeOffsetChange {
        ref_id: Ref,
    },
    SystemTask {
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMessage {
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        token: PreparedScalarMessageToken,
        priority: bool,
    },
}

#[derive(Debug)]
enum PreparedScalarExitReason {
    Normal,
    SystemLimit,
    Kill,
    Killed,
}

#[derive(Debug)]
enum PreparedScalarMessageToken {
    Preserve,
    Reset,
}

#[derive(Debug)]
enum PreparedTwoRootSignal {
    TimeOffsetChange {
        ref_id: Ref,
    },
    DownTagAndReason {
        ref_id: Ref,
        object: MonitorObject,
    },
    ExitReasonAndTrace {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
        link_exit: bool,
        normal_kills: bool,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
    AliasMessageAndTrace {
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
}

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
        match self {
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
        }
    }

    fn into_recipe_kind(self) -> ResidentSignalRecipeKind {
        match self {
            Self::Zero { storage: _, signal } => match signal {
                Signal::Exit {
                    from,
                    origin,
                    reason,
                    link_exit,
                    normal_kills,
                    trace_token: None,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: match reason {
                        ExitReason::Normal => ResidentSignalExitKind::Normal,
                        ExitReason::SystemLimit => ResidentSignalExitKind::SystemLimit,
                        ExitReason::Kill | ExitReason::LinkedKill => ResidentSignalExitKind::Kill,
                        ExitReason::Killed => ResidentSignalExitKind::Killed,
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
                        ExitReason::Kill | ExitReason::LinkedKill => ResidentSignalExitKind::Kill,
                        ExitReason::Killed => ResidentSignalExitKind::Killed,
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
                    origin,
                    link_exit,
                    normal_kills,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: ResidentSignalExitKind::Abnormal,
                    link_exit,
                    normal_kills,
                    trace: None,
                    priority,
                },
                PreparedOneRootSignal::ExitTrace {
                    from,
                    origin,
                    reason,
                    link_exit,
                    normal_kills,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: match reason {
                        PreparedScalarExitReason::Normal => ResidentSignalExitKind::Normal,
                        PreparedScalarExitReason::SystemLimit => {
                            ResidentSignalExitKind::SystemLimit
                        }
                        PreparedScalarExitReason::Kill => ResidentSignalExitKind::Kill,
                        PreparedScalarExitReason::Killed => ResidentSignalExitKind::Killed,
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
                PreparedOneRootSignal::Down { ref_id, object } => ResidentSignalRecipeKind::Down {
                    ref_id,
                    object,
                    tagged: false,
                },
                PreparedOneRootSignal::TimeOffsetChange { ref_id } => {
                    ResidentSignalRecipeKind::TimeOffsetChange {
                        ref_id,
                        tagged: false,
                    }
                }
                PreparedOneRootSignal::SystemTask { requester, kind } => {
                    ResidentSignalRecipeKind::SystemTask { requester, kind }
                }
                PreparedOneRootSignal::AliasMessage {
                    alias,
                    from,
                    token,
                    priority,
                } => ResidentSignalRecipeKind::AliasMessage {
                    alias,
                    from,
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
                PreparedTwoRootSignal::TimeOffsetChange { ref_id } => {
                    ResidentSignalRecipeKind::TimeOffsetChange {
                        ref_id,
                        tagged: true,
                    }
                }
                PreparedTwoRootSignal::DownTagAndReason { ref_id, object } => {
                    ResidentSignalRecipeKind::Down {
                        ref_id,
                        object,
                        tagged: true,
                    }
                }
                PreparedTwoRootSignal::ExitReasonAndTrace {
                    from,
                    origin,
                    link_exit,
                    normal_kills,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: ResidentSignalExitKind::Abnormal,
                    link_exit,
                    normal_kills,
                    trace: Some(metadata),
                    priority,
                },
                PreparedTwoRootSignal::AliasMessageAndTrace {
                    alias,
                    from,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::AliasMessage {
                    alias,
                    from,
                    token: ResidentStagedSeqTrace::Live(metadata),
                    priority,
                },
            },
        }
    }
}

impl PreparedOneRootSignal {
    fn install(self, root: ExecutionWord) -> Signal {
        match self {
            Self::ExitReason {
                from,
                origin,
                link_exit,
                normal_kills,
                priority,
            } => Signal::Exit {
                from,
                origin,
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
                origin,
                reason,
                link_exit,
                normal_kills,
                metadata,
                priority,
            } => Signal::Exit {
                from,
                origin,
                reason: match reason {
                    PreparedScalarExitReason::Normal => ExitReason::Normal,
                    PreparedScalarExitReason::SystemLimit => ExitReason::SystemLimit,
                    PreparedScalarExitReason::Kill => ExitReason::Kill,
                    PreparedScalarExitReason::Killed => ExitReason::Killed,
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
                tag: None,
            },
            Self::TimeOffsetChange { ref_id } => Signal::TimeOffsetChange {
                ref_id,
                offset: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                tag: None,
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
                from,
                token,
                priority,
            } => Signal::AliasMsg {
                alias,
                from,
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

impl PreparedTwoRootSignal {
    fn install(self, first: ExecutionWord, second: ExecutionWord) -> Signal {
        match self {
            Self::TimeOffsetChange { ref_id } => Signal::TimeOffsetChange {
                ref_id,
                offset: crate::signal_queue::ResidentSignalRoot::unpublished(second),
                tag: Some(crate::signal_queue::ResidentSignalRoot::unpublished(first)),
            },
            Self::DownTagAndReason { ref_id, object } => Signal::Down {
                ref_id,
                object,
                tag: Some(crate::signal_queue::ResidentSignalRoot::unpublished(first)),
                reason: crate::signal_queue::ResidentSignalRoot::unpublished(second),
            },
            Self::ExitReasonAndTrace {
                from,
                origin,
                link_exit,
                normal_kills,
                metadata,
                priority,
            } => Signal::Exit {
                from,
                origin,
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
                from,
                metadata,
                priority,
            } => Signal::AliasMsg {
                alias,
                from,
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

impl ResidentSignalPublicationRecipe {
    /// Observe an untagged DOWN before the destination owner qualifies the
    /// monitor origin's custom tag. The exact reference is identity-only.
    /// Exact persistent origin qualification before destination installation.
    #[doc(hidden)]
    pub fn time_offset_reference(&self) -> Option<&Ref> {
        match &self.kind {
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, .. } => Some(ref_id),
            _ => None,
        }
    }

    pub(crate) fn untagged_down_ref(&self) -> Option<&Ref> {
        match &self.kind {
            ResidentSignalRecipeKind::Down {
                ref_id,
                tagged: false,
                ..
            }
            | ResidentSignalRecipeKind::TimeOffsetChange {
                ref_id,
                tagged: false,
            } => Some(ref_id),
            _ => None,
        }
    }

    /// Attach one immutable observer-owned tag to an untagged DOWN recipe.
    ///
    /// Storage is reserved before the original reason cohort is moved. On
    /// failure the guarded producer front and its exact reason remain intact.
    pub(crate) fn try_attach_down_tag(&mut self, tag: OwnedTerm) -> Result<(), ()> {
        if self.untagged_down_ref().is_none()
            || !matches!(&self.roots, Some(ResidentSignalOwnedRoots::Cohort(roots)) if roots.len() == 1)
        {
            return Err(());
        }
        let mut roots = Vec::new();
        roots.try_reserve_exact(2).map_err(|_| ())?;
        let Some(ResidentSignalOwnedRoots::Cohort(reason)) = self.roots.take() else {
            unreachable!("one qualified untagged DOWN retains its reason cohort")
        };
        roots.push(tag);
        roots.extend(reason.into_terms());
        debug_assert_eq!(roots.len(), 2);
        self.roots = Some(ResidentSignalOwnedRoots::Batch(roots));
        let tagged = match &mut self.kind {
            ResidentSignalRecipeKind::Down { tagged, .. }
            | ResidentSignalRecipeKind::TimeOffsetChange { tagged, .. } => tagged,
            _ => unreachable!("one qualified untagged notification retains its purpose"),
        };
        *tagged = true;
        Ok(())
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn exact_owned_roots(
        roots: Option<ResidentSignalOwnedRoots>,
        expected: usize,
        kind: ResidentSignalRecipeKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let observed = roots.as_ref().map_or(0, |roots| match roots {
            ResidentSignalOwnedRoots::Cohort(cohort) => cohort.len(),
            ResidentSignalOwnedRoots::Batch(roots) => roots.len(),
            ResidentSignalOwnedRoots::ExitReasonAndTrace { .. } => 2,
        });
        if observed != expected {
            return Err(ResidentSignalRecipeRejection::RootArity {
                expected,
                observed,
                draft: ResidentSignalPublicationDraft { roots, kind },
            });
        }
        Ok(Self { roots, kind })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn exact(
        roots: Option<OwnedTermCohort>,
        expected: usize,
        kind: ResidentSignalRecipeKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let roots = roots.map(ResidentSignalOwnedRoots::Cohort);
        Self::exact_owned_roots(roots, expected, kind)
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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
                origin: ResidentSignalExitOrigin::LocalSource,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            },
        )
    }

    /// Prepare a scalar normal exit and its optional trace label.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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

    /// Publish a scalar `killed` reason from a direct-kill owner terminal.
    /// The linked recipient may trap it and must not treat it as a new kill.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn killed_exit(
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
            ResidentSignalExitKind::Killed,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare an abnormal exit. Roots are ordered as reason, then optional
    /// sequential-trace label.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn selected_exact_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<InboxSeqTraceTokenMetadata>,
        link_exit: bool,
        origin: ResidentSignalExitOrigin,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = usize::from(reason == SelectedInboundDistExitReasonKind::Abnormal)
            + usize::from(trace.is_some());
        let roots = (!roots.is_empty()).then_some(ResidentSignalOwnedRoots::Batch(roots));
        let reason = match reason {
            SelectedInboundDistExitReasonKind::Normal => ResidentSignalExitKind::Normal,
            SelectedInboundDistExitReasonKind::Kill => ResidentSignalExitKind::Kill,
            SelectedInboundDistExitReasonKind::Abnormal => ResidentSignalExitKind::Abnormal,
        };
        let kind = ResidentSignalRecipeKind::Exit {
            from,
            origin,
            reason,
            link_exit,
            normal_kills: false,
            trace: trace.map(InboxSeqTraceTokenMetadata::into_metadata),
            // Plain pid-targeted EXIT/EXIT2 has no EEP-76 priority bit. A
            // linked receiver derives priority from its exact relationship.
            priority: false,
        };
        Self::exact_owned_roots(roots, expected, kind)
    }

    /// Bind one selected VM-local exit from canonical owned roles.
    ///
    /// The later destination fold still validates `from` against its VM
    /// identity domain. This constructor is therefore the only valid route for
    /// cross-scheduler and other local producers.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_local_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<InboxSeqTraceTokenMetadata>,
        link_exit: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::selected_exact_exit(
            from,
            reason,
            roots,
            trace,
            link_exit,
            ResidentSignalExitOrigin::LocalSource,
        )
    }

    /// Bind a failed selected link to its exact caller-owned relationship.
    /// The destination fold validates the active link before accepting the
    /// synthetic source, including an external-shaped stale or disconnected PID.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_link_failure(
        from: dreamvm_term::Pid,
        roots: Vec<OwnedTerm>,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::selected_exact_exit(
            from,
            SelectedInboundDistExitReasonKind::Abnormal,
            roots,
            None,
            true,
            ResidentSignalExitOrigin::SelectedLinkFailure,
        )
    }

    /// Bind one selected inbound `EXIT` or `EXIT2` from canonical owned roles.
    ///
    /// Roles are ordered as an abnormal reason first and a sequence-trace
    /// label second. Distribution ingress validates the remote source before
    /// selecting this constructor. The scheduler reserves exact role storage
    /// before materializing either immutable ETF recipe, so this constructor
    /// performs no allocation and cannot split signal publication from token
    /// install.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_inbound_dist_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<InboxSeqTraceTokenMetadata>,
        link_exit: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::selected_exact_exit(
            from,
            reason,
            roots,
            trace,
            link_exit,
            ResidentSignalExitOrigin::ValidatedInboundDistribution,
        )
    }

    /// Bind one selected ALTACT process-alias exit from canonical owned roles.
    ///
    /// Initial resolution selects the receiver route. The authored alias stays
    /// in the recipe so its lifetime and EEP-76 priority gate are requalified
    /// at the ordered receiver fold, matching OTP's `handle_exit_signal`.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_inbound_dist_alias_exit(
        from: dreamvm_term::Pid,
        alias: Ref,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<InboxSeqTraceTokenMetadata>,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let mut recipe = Self::selected_inbound_dist_exit(from, reason, roots, trace, false)?;
        let ResidentSignalRecipeKind::Exit {
            priority: recipe_priority,
            origin,
            ..
        } = &mut recipe.kind
        else {
            unreachable!("an inbound exit constructor always binds an exit recipe")
        };
        *recipe_priority = priority;
        *origin = ResidentSignalExitOrigin::ValidatedInboundAlias(alias);
        Ok(recipe)
    }

    /// Bind a selected local direct exit with prequalified priority.
    ///
    /// This scalar cross-scheduler envelope has already resolved its target;
    /// authored aliases use `selected_local_alias_exit` instead.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_local_priority_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<InboxSeqTraceTokenMetadata>,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let mut recipe = Self::selected_local_exit(from, reason, roots, trace, false)?;
        let ResidentSignalRecipeKind::Exit {
            priority: recipe_priority,
            ..
        } = &mut recipe.kind
        else {
            unreachable!("a local alias-exit constructor always binds an exit recipe")
        };
        *recipe_priority = priority;
        Ok(recipe)
    }

    /// Bind an authored local alias to its exact exit recipe.
    ///
    /// The receiver requalifies alias lifetime and priority at the ordered
    /// signal fold, as OTP does in `handle_exit_signal`.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_local_alias_exit(
        from: dreamvm_term::Pid,
        alias: Ref,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let mut recipe = Self::selected_local_priority_exit(from, reason, roots, None, priority)?;
        let ResidentSignalRecipeKind::Exit { origin, .. } = &mut recipe.kind else {
            unreachable!("an alias exit constructor always binds an exit recipe")
        };
        *origin = ResidentSignalExitOrigin::LocalAlias(alias);
        Ok(recipe)
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn normal_port_exit(
        from: dreamvm_term::Port,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, None, ResidentSignalExitKind::Normal)
    }

    /// Prepare one abnormal port-exit reason.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn abnormal_port_exit(
        from: dreamvm_term::Port,
        roots: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, Some(roots), ResidentSignalExitKind::Abnormal)
    }

    /// Prepare the canonical offset source for one persistent clock notification.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original offset source"
    )]
    pub fn time_offset_change(
        ref_id: Ref,
        offset: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact_owned_roots(
            Some(ResidentSignalOwnedRoots::Cohort(offset)),
            1,
            ResidentSignalRecipeKind::TimeOffsetChange {
                ref_id,
                tagged: false,
            },
        )
    }

    /// Prepare one monitor DOWN reason.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn down(
        ref_id: Ref,
        object: MonitorObject,
        roots: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact(
            Some(roots),
            1,
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged: false,
            },
        )
    }

    /// Prepare one custom-tag monitor DOWN. Roots are ordered as tag, reason.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn tagged_down(
        ref_id: Ref,
        object: MonitorObject,
        roots: Vec<OwnedTerm>,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact_owned_roots(
            Some(ResidentSignalOwnedRoots::Batch(roots)),
            2,
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged: true,
            },
        )
    }

    /// Recover one rejected custom-tag DOWN into its exact tag and reason.
    ///
    /// Destination batch admission is the only caller. Returning the tag first
    /// lets the monitor origin reinstall it before the newly-built reason is
    /// retired and the durable distribution event retries.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched recipe returns unchanged with its tag and reason owners intact"
    )]
    pub fn into_tagged_down_sources(self) -> Result<(OwnedTerm, OwnedTerm), Self> {
        let Self { roots, kind } = self;
        if !matches!(kind, ResidentSignalRecipeKind::Down { tagged: true, .. }) {
            return Err(Self { roots, kind });
        }
        let Some(ResidentSignalOwnedRoots::Batch(mut roots)) = roots else {
            return Err(Self { roots, kind });
        };
        if roots.len() != 2 {
            return Err(Self {
                roots: Some(ResidentSignalOwnedRoots::Batch(roots)),
                kind,
            });
        }
        let reason = roots.pop().expect("a tagged DOWN retains its reason");
        let tag = roots.pop().expect("a tagged DOWN retains its custom tag");
        Ok((tag, reason))
    }

    /// Prepare one system-task request identifier.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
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
    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn alias_message(
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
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
                from,
                token,
                priority,
            },
        )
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
                    ResidentSignalOwnedRoots::Batch(_) => {
                        unreachable!("an owner-exit recipe never owns an alias root batch")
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
            ResidentSignalRecipeKind::TimeOffsetChange { .. }
            | ResidentSignalRecipeKind::PortExit { .. }
            | ResidentSignalRecipeKind::SystemTask { .. }
            | ResidentSignalRecipeKind::AliasMessage { .. } => {
                unreachable!("the owner-exit replacement census excludes this recipe")
            }
        }
    }

    fn is_high_priority(&self) -> bool {
        if matches!(
            &self.kind,
            ResidentSignalRecipeKind::Exit {
                origin: ResidentSignalExitOrigin::LocalAlias(_)
                    | ResidentSignalExitOrigin::ValidatedInboundAlias(_),
                ..
            }
        ) {
            return false;
        }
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
                origin,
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
                        origin,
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
                        origin,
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
                        origin,
                        reason: ExitReason::Kill,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Killed, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        origin,
                        reason: ExitReason::Killed,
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
                        origin,
                        link_exit,
                        normal_kills,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Normal, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        origin,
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
                            origin,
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
                        origin,
                        reason: PreparedScalarExitReason::Kill,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Killed, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        origin,
                        reason: PreparedScalarExitReason::Killed,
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
                        origin,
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
                ResidentSignalExitKind::Killed => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::Killed,
                    },
                },
                ResidentSignalExitKind::Abnormal => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::PortExitReason { from },
                },
            },
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged,
            } => {
                if tagged {
                    PreparedSignalTarget::Two {
                        storage,
                        purpose: PreparedTwoRootSignal::DownTagAndReason { ref_id, object },
                    }
                } else {
                    PreparedSignalTarget::One {
                        storage,
                        purpose: PreparedOneRootSignal::Down { ref_id, object },
                    }
                }
            }
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, tagged } => {
                if tagged {
                    PreparedSignalTarget::Two {
                        storage,
                        purpose: PreparedTwoRootSignal::TimeOffsetChange { ref_id },
                    }
                } else {
                    PreparedSignalTarget::One {
                        storage,
                        purpose: PreparedOneRootSignal::TimeOffsetChange { ref_id },
                    }
                }
            }
            ResidentSignalRecipeKind::SystemTask { requester, kind } => PreparedSignalTarget::One {
                storage,
                purpose: PreparedOneRootSignal::SystemTask { requester, kind },
            },
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            } => match token {
                ResidentStagedSeqTrace::Preserve => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::AliasMessage {
                        alias,
                        from,
                        token: PreparedScalarMessageToken::Preserve,
                        priority,
                    },
                },
                ResidentStagedSeqTrace::Reset => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::AliasMessage {
                        alias,
                        from,
                        token: PreparedScalarMessageToken::Reset,
                        priority,
                    },
                },
                ResidentStagedSeqTrace::Live(metadata) => PreparedSignalTarget::Two {
                    storage,
                    purpose: PreparedTwoRootSignal::AliasMessageAndTrace {
                        alias,
                        from,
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
                origin,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            } => {
                let _: &dreamvm_term::Pid = from;
                let _: &ResidentSignalExitOrigin = origin;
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
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged,
            } => {
                let _: &Ref = ref_id;
                let _: &MonitorObject = object;
                let _: &bool = tagged;
            }
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, tagged } => {
                let _: &Ref = ref_id;
                let _: &bool = tagged;
            }
            ResidentSignalRecipeKind::SystemTask { requester, kind } => {
                let _: &dreamvm_term::Pid = requester;
                let _: &StagedSystemTaskKind = kind;
            }
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            } => {
                let _: &Ref = alias;
                let _: &dreamvm_resources::SelectedMessageFrom = from;
                let _: &ResidentStagedSeqTrace = token;
                let _: &bool = priority;
            }
        }
    }
}

/// Complete unvalidated signal purpose retained across typed arity rejection.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSignalPublicationDraft {
    #[allow(
        dead_code,
        reason = "the unconsumed rejection draft owns root retirement"
    )]
    roots: Option<ResidentSignalOwnedRoots>,
    #[allow(
        dead_code,
        reason = "the rejection retains the complete original purpose metadata"
    )]
    kind: ResidentSignalRecipeKind,
}

/// Typed mismatch between one purpose recipe and its detached root cohort.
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentInboxPublicationReservationRejection {
    /// Another prepared or committed publication still owns the inbox.
    Busy,
    /// This inbox exhausted its checked, never-reused epoch space.
    EpochExhausted,
}

/// Why a scheduler-built message could not reserve its exact mailbox shape.
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageInsertionReservationRejection {
    RootArity,
    CounterOverflow,
    Reservation(ResidentInboxPublicationReservationRejection),
    Allocation(std::collections::TryReserveError),
}

/// Allocation-complete replacement of one deferred-message placeholder.
///
/// The retained publication reservation freezes the exact inbox structure
/// while the destination heap builds one bounded slice. Yielding drops this
/// token without changing the queue. Completion consumes it after the built
/// message tuple has been projected into private scheduler scratch.
#[doc(hidden)]
#[must_use = "a deferred-message reservation must publish or cancel"]
pub struct DeferredMessagePublicationReservation {
    reservation: InboxPublicationReservation,
    final_state: InboxPublicationFinalState,
    index: usize,
    id: u64,
    message_count: usize,
}

/// Allocation-complete conversion of one selected signal-fold placeholder.
#[doc(hidden)]
#[must_use = "a signal-fold reservation must publish or cancel"]
pub struct ResidentSignalFoldPublicationReservation {
    reservation: InboxPublicationReservation,
    final_state: InboxPublicationFinalState,
    index: usize,
    generation: core::num::NonZeroU64,
    monitor_down: Option<ResidentMonitorDownMessageBox>,
    priority: bool,
    root_count: usize,
}

impl ResidentSignalFoldPublicationReservation {
    /// Exact identity of the message reserved by this signal conversion.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        SelectedInboxMessageBookmark {
            priority: self.priority,
            epoch: self.reservation.epoch,
        }
    }
}

/// Precommit rejection of an exact resident inbox publication credit.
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

#[derive(Debug)]
struct InboxPublicationBrand {
    issued_epoch: AtomicU64,
    active_epoch: AtomicU64,
}

#[derive(Debug)]
struct InboxPublicationIdentity {
    brand: Arc<InboxPublicationBrand>,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InboxPublicationSnapshot {
    entries_len: usize,
    entries_capacity: usize,
    priority_messages_len: usize,
    priority_messages_capacity: usize,
    save_ptr: usize,
    priority_save_ptr: usize,
    message_counts: u64,
    signal_count: usize,
    signal_floor: usize,
    removals: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InboxPublicationFinalState {
    entries_len: usize,
    entries_capacity: usize,
    priority_messages_len: usize,
    priority_messages_capacity: usize,
    save_ptr: usize,
    priority_save_ptr: usize,
    message_counts: u64,
    signal_count: usize,
    signal_floor: usize,
    removals: u64,
}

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
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            message_counts,
            signal_count: self.signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        })
    }

    fn after_signal(self, signal_count: usize) -> Option<InboxPublicationFinalState> {
        Some(InboxPublicationFinalState {
            entries_len: self.entries_len.checked_add(1)?,
            entries_capacity: self.entries_capacity,
            priority_messages_len: self.priority_messages_len,
            priority_messages_capacity: self.priority_messages_capacity,
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            message_counts: self.message_counts,
            signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct InboxPublicationRollback {
    snapshot: InboxPublicationSnapshot,
}

#[derive(Debug)]
struct InboxPublicationReservation {
    brand: Arc<InboxPublicationBrand>,
    epoch: NonZeroU64,
    rollback: Option<InboxPublicationRollback>,
    cancel_on_drop: bool,
}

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
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared resident signal must install or retire"]
pub struct PreparedResidentSignalPublication {
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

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
#[doc(hidden)]
#[must_use = "a prevalidated system-task reply must install or retire"]
pub struct PrevalidatedResidentSystemTaskReplyPublication {
    reservation: InboxMessageInsertionReservation,
    request_id: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tag: erly_symbols::Atom,
    result: ResidentSystemTaskReplyResult,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected call trace.
#[doc(hidden)]
#[must_use = "a prevalidated call trace must install or retire"]
pub struct PrevalidatedResidentCallTracePublication {
    reservation: InboxMessageInsertionReservation,
    roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tracee: ResidentTraceIdentity,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    shape: ResidentCallTraceShape,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected ordinary send trace.
#[doc(hidden)]
#[must_use = "a prevalidated send trace must install or retire"]
pub struct PrevalidatedResidentSendTracePublication {
    reservation: InboxMessageInsertionReservation,
    roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tracee: dreamvm_term::Pid,
    target: Option<ResidentSendTraceTarget>,
    operation: ResidentSendTraceOperation,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected sequential SEND event.
#[doc(hidden)]
#[must_use = "a prevalidated sequential SEND event must install or retire"]
pub struct PrevalidatedResidentSeqTraceSendPublication {
    generation: Option<crate::SeqTraceGenerationStamp>,
    reservation: InboxMessageInsertionReservation,
    roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    last_count: i64,
    serial: i64,
    sender: dreamvm_term::Pid,
    receiver: ResidentSeqTraceSendReceiver,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl std::fmt::Debug for PrevalidatedResidentSendTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSendTracePublication")
            .field("tracee", &self.tracee)
            .field("target", &self.target)
            .field("operation", &self.operation)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PrevalidatedResidentSeqTraceSendPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSeqTraceSendPublication")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Credit-validated destination build for one selected process-exit trace.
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

/// Credit-validated destination build for one sequential-trace receive event.
#[doc(hidden)]
#[must_use = "a prevalidated receive trace must install or retire"]
pub struct PrevalidatedResidentSeqTraceReceivePublication {
    generation: Option<crate::SeqTraceGenerationStamp>,
    reservation: InboxMessageInsertionReservation,
    roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    last_count: i64,
    serial: i64,
    sender: Option<dreamvm_term::Pid>,
    receiver: ResidentSeqTraceEventTarget,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl std::fmt::Debug for PrevalidatedResidentSeqTraceReceivePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSeqTraceReceivePublication")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PrevalidatedResidentCallTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentCallTracePublication")
            .field("tracee", &self.tracee)
            .field("shape", &self.shape)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

impl std::fmt::Debug for PrevalidatedResidentExitTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentExitTracePublication")
            .field("tracee", &self.tracee)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PrevalidatedResidentSystemTaskReplyPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSystemTaskReplyPublication")
            .field("tag", &self.tag)
            .field("result", &self.result)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct ResidentSignalPublicationCredit {
    reservation: InboxPublicationReservation,
    after_signal_count: usize,
    final_state: InboxPublicationFinalState,
}

/// Failure before one signal owns destination capacity or resident slots.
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

impl ResidentSignalPublicationPreparationError {
    /// Recover the exact unconsumed recipe.
    pub fn into_recipe(self) -> ResidentSignalPublicationRecipe {
        match self {
            Self::Reservation { recipe, .. }
            | Self::Allocation { recipe, .. }
            | Self::CounterOverflow { recipe } => recipe,
        }
    }
}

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
/// Detached sources fill them through their canonical heap installer. A copied
/// arrival reads its original Inbox root at the front and keeps its coordinates
/// unchanged. No raw word or mutable slot is exposed.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared resident mailbox publication must install or retire"]
pub struct PreparedResidentInboxPublication {
    credit: ResidentInboxPublicationCredit,
    source: ResidentStagedMessageSource,
    payload: ExecutionWord,
    token: ResidentInboxMsgToken,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[derive(Debug)]
struct ResidentInboxPublicationCredit {
    reservation: InboxPublicationReservation,
    after_counts: u64,
    final_state: InboxPublicationFinalState,
}

/// Allocation-complete slot for one scheduler-built mailbox message.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a reserved mailbox insertion must publish or cancel"]
pub struct InboxMessageInsertionReservation {
    credit: ResidentInboxPublicationCredit,
    token: InboxMessageTokenPurpose,
    monitor_down: Option<ResidentMonitorDownMessageBox>,
    priority: bool,
    root_count: usize,
}

/// One routes-disabled copied message reserved for direct final Inbox entry.
///
/// The payload stays inline in this carrier while the receiver graph copy is
/// prepared. Its exact Inbox lane, counters, and publication epoch are already
/// reserved, so consuming the built root publishes without another allocation.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared owner-local message must publish or cancel"]
pub struct PreparedOwnerLocalDirectMessage {
    reservation: InboxMessageInsertionReservation,
    payload: ExecutionWord,
    installed: bool,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedOwnerLocalDirectMessage {
    /// Exact bookmark available before the receiver graph copy commits.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        self.reservation.selected_message_bookmark()
    }

    /// Consume the one-root graph-copy result into its reserved final root.
    ///
    /// # Errors
    /// Returns the original result if it did not contain exactly one output.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete unpublished graph-copy result"
    )]
    pub fn install(
        &mut self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_gc::ProcessBuiltTerm> {
        if built.cohort_len() != Some(1) {
            return Err(built);
        }
        let cohort = built.into_cohort().expect("one root is an output cohort");
        let value = cohort
            .into_values()
            .next()
            .expect("one copied payload has one output");
        value.publish_into(&mut self.payload);
        self.installed = true;
        Ok(())
    }
}

/// One ordered alias signal reserved while its stopped Inbox stays borrowed.
#[doc(hidden)]
pub struct PreparedOwnerLocalAliasSignal<'inbox> {
    inbox: &'inbox mut Inbox,
    credit: ResidentSignalPublicationCredit,
    target: PreparedSignalTarget,
}

impl PreparedOwnerLocalAliasSignal<'_> {
    /// Install one copied payload and publish the original ordered alias signal.
    ///
    /// # Errors
    /// Returns the original result when it does not contain one output.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn publish(
        self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_gc::ProcessBuiltTerm> {
        if built.cohort_len() != Some(1) {
            return Err(built);
        }
        let Self {
            inbox,
            mut credit,
            target,
        } = self;
        let mut root = dreamvm_term::execution_word_proof().non_value();
        built
            .into_cohort()
            .expect("one copied alias payload")
            .into_values()
            .next()
            .expect("one copied output")
            .publish_into(&mut root);
        let signal = target.install([root, dreamvm_term::execution_word_proof().non_value()]);
        credit.reservation.arm_postcommit();
        let incident = inbox.publish_scheduler_resident_inbox_postcommit(
            SchedulerResidentInboxPostcommitPublication {
                kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
                retirement_incident: false,
                _thread_bound: std::marker::PhantomData,
            },
        );
        assert!(!incident, "a lexical alias copy retires no imported source");
        Ok(())
    }
}

impl InboxMessageInsertionReservation {
    /// Identity of the message this exact reservation will publish.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        SelectedInboxMessageBookmark {
            priority: self.priority,
            epoch: self.credit.reservation.epoch,
        }
    }
}

/// Credit-validated resident message awaiting its exact scheduler heap install.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prevalidated resident message must install in its exact scheduler terminal"]
pub struct PrevalidatedResidentInboxPublication {
    credit: ResidentInboxPublicationCredit,
    source: ResidentStagedMessageSource,
    payload: ExecutionWord,
    token: ResidentInboxMsgToken,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Installed inbox payload owned only by the scheduler's mandatory terminal.
#[derive(Debug)]
enum SchedulerResidentInboxPostcommitKind {
    Message {
        credit: ResidentInboxPublicationCredit,
        entry: InboxEntry,
        priority: bool,
        from: Option<dreamvm_resources::SelectedMessageFrom>,
        event_generation: Option<crate::SeqTraceGenerationStamp>,
        same_owner_arrival: Option<SameOwnerInboxArrival>,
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
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a committed resident inbox publication must publish before the scheduler terminal returns"]
pub struct SchedulerResidentInboxPostcommitPublication {
    kind: SchedulerResidentInboxPostcommitKind,
    retirement_incident: bool,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl SchedulerResidentInboxPostcommitPublication {
    /// Borrow a staged message's exact source identity before publication.
    #[doc(hidden)]
    pub fn selected_message_from(&self) -> Option<&dreamvm_resources::SelectedMessageFrom> {
        match &self.kind {
            SchedulerResidentInboxPostcommitKind::Message { from, .. } => from.as_ref(),
            SchedulerResidentInboxPostcommitKind::Signal { .. } => None,
        }
    }

    /// Identify the exact message that this carrier will append.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> Option<SelectedInboxMessageBookmark> {
        let SchedulerResidentInboxPostcommitKind::Message {
            entry:
                InboxEntry::Message {
                    publication_epoch: Some(epoch),
                    ..
                },
            priority,
            from: Some(_),
            ..
        } = &self.kind
        else {
            return None;
        };
        Some(SelectedInboxMessageBookmark {
            priority: *priority,
            epoch: *epoch,
        })
    }
}

/// Exact inbox authority for one allocation-complete postcommit publication.
///
/// The reservation and prevalidation phases retain no inbox borrow, so the
/// scheduler may construct its complete root inventory and commit the heap
/// install. Only then does it bind the opaque postcommit carrier back to the
/// exact process inbox. Consuming this session performs the no-error queue
/// publication while the mutable inbox authority remains unforgeable.
#[doc(hidden)]
#[must_use = "a prepared postcommit inbox publication must publish before the scheduler terminal returns"]
pub struct PreparedSchedulerResidentInboxPostcommitPublication<'inbox> {
    inbox: &'inbox mut Inbox,
    publication: SchedulerResidentInboxPostcommitPublication,
}

impl PreparedSchedulerResidentInboxPostcommitPublication<'_> {
    /// Publish the installed message or signal without allocation or failure.
    #[doc(hidden)]
    pub fn publish(self) -> bool {
        let Self { inbox, publication } = self;
        inbox.publish_scheduler_resident_inbox_postcommit(publication)
    }
}

/// Temporary reason a guarded staged front could not enter its destination.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxPublicationRetry<InventoryError> {
    /// The complete holder inventory was temporarily unavailable.
    Inventory(InventoryError),
    /// Exact root scratch could not be reserved before source transit.
    RootScratchAllocation,
}

/// One brand-validated selected staged entry awaiting its holder inventory.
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
    /// Destination-built selected call-trace message.
    CallTrace(PrevalidatedResidentCallTracePublication),
    /// Destination-built selected ordinary send-trace message.
    SendTrace(PrevalidatedResidentSendTracePublication),
    /// Destination-built selected sequential SEND event.
    SeqTraceSend(PrevalidatedResidentSeqTraceSendPublication),
    /// Destination-built selected process-exit trace message.
    ExitTrace(PrevalidatedResidentExitTracePublication),
    /// Destination-built sequential-trace receive event.
    SeqTraceReceive(PrevalidatedResidentSeqTraceReceivePublication),
    /// Destination-prevalidated request retaining its exact false reply.
    SystemTaskRequest {
        publication: PrevalidatedResidentSignalPublication,
        failure: Option<Box<crate::PreparedResidentSignalDelivery>>,
    },
}

/// Failure before one selected staged front enters source transit.
#[doc(hidden)]
pub enum ResidentStagedPublicationPreparationFailure {
    /// Temporary recipe storage rejection retained the exact entry.
    Retry(StagedEntry),
    /// A permanent brand, counter, or source invariant rejected the entry.
    Fatal(StagedEntry),
}

/// Why a native holder could not consume one selected staged front.
#[doc(hidden)]
pub enum ResidentRootlessStagedPublicationPreparationFailure {
    /// A rooted message or recipe remains ordered until a rooted holder runs.
    Rooted,
    /// A permanent brand, counter, or source invariant rejected the entry.
    Fatal,
}

/// Precommit failure from the sole scheduler-owned resident inbox installer.
#[derive(Debug)]
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "pretransit retry variants retain the exact move-only source needed to restore the producer front"
)]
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
    /// No source entered transit; restore this exact call trace at front.
    RetryCallTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentCallTraceRecipe,
    },
    /// No source entered transit; restore this exact send trace at front.
    RetrySendTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSendTraceRecipe,
    },
    /// No source entered transit; restore this exact seq SEND at front.
    RetrySeqTraceSend {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSeqTraceSendRecipe,
    },
    /// No source entered transit; restore this exact exit trace at front.
    RetryExitTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentExitTraceRecipe,
    },
    /// No source entered transit; restore this exact receive trace at front.
    RetrySeqTraceReceive {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSeqTraceReceiveRecipe,
    },
    /// The message source or term domain was permanently invalid.
    MessagePreparation,
    /// The signal source, arity, atom, or term domain was permanently invalid.
    SignalPreparation,
    /// The system-task reply source or term build was permanently invalid.
    SystemTaskReplyPreparation,
    /// The call-trace term build was permanently invalid.
    CallTracePreparation,
    /// The ordinary send-trace source or term build was permanently invalid.
    SendTracePreparation,
    /// The sequential SEND source or term build was permanently invalid.
    SeqTraceSendPreparation,
    /// The exit-trace source or term build was permanently invalid.
    ExitTracePreparation,
    /// The receive-trace source or term build was permanently invalid.
    SeqTraceReceivePreparation,
    /// The prepared source rejected after entering its one-way transit.
    Install(RegionSetFragmentInstallFailure),
}

fn restore_prevalidated_message(
    credit: ResidentInboxPublicationCredit,
    source: ResidentStagedMessageSource,
    token: ResidentInboxMsgToken,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
) -> ResidentStagedMessage {
    drop(credit);
    let token = match token {
        ResidentInboxMsgToken::Undefined => ResidentStagedSeqTrace::Preserve,
        ResidentInboxMsgToken::Nil => ResidentStagedSeqTrace::Reset,
        ResidentInboxMsgToken::Token(token) => ResidentStagedSeqTrace::Live(token.metadata),
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("a staged user message cannot carry monitor-DOWN metadata")
        }
    };
    ResidentStagedMessage {
        source,
        token,
        priority,
        from,
    }
}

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

fn restore_prepared_message(
    publication: PreparedResidentInboxPublication,
) -> ResidentStagedMessage {
    let PreparedResidentInboxPublication {
        credit,
        source,
        payload: _,
        token,
        priority,
        from,
        _thread_bound: _,
    } = publication;
    restore_prevalidated_message(credit, source, token, priority, from)
}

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

fn restore_prevalidated_call_trace(
    publication: PrevalidatedResidentCallTracePublication,
) -> ResidentCallTraceRecipe {
    let PrevalidatedResidentCallTracePublication {
        reservation,
        roots,
        plan,
        tracee,
        timestamp,
        shape,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled call trace retains its semantic plan"));
    ResidentCallTraceRecipe::from_prepared_parts(
        roots.expect("an uninstalled call-trace event retains its roots"),
        tracee,
        timestamp,
        shape,
    )
}

fn restore_prevalidated_send_trace(
    publication: PrevalidatedResidentSendTracePublication,
) -> ResidentSendTraceRecipe {
    let PrevalidatedResidentSendTracePublication {
        reservation,
        roots,
        plan,
        tracee,
        target,
        operation,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled send trace retains its semantic plan"));
    ResidentSendTraceRecipe::from_prepared_parts(
        roots.expect("an uninstalled send trace retains its message root"),
        tracee,
        target,
        operation,
        timestamp,
    )
}

fn restore_prevalidated_seq_trace_send(
    publication: PrevalidatedResidentSeqTraceSendPublication,
) -> ResidentSeqTraceSendRecipe {
    let PrevalidatedResidentSeqTraceSendPublication {
        generation,
        reservation,
        roots,
        plan,
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled seq SEND retains its semantic plan"));
    ResidentSeqTraceSendRecipe::from_prepared_parts(
        roots.expect("an uninstalled seq SEND retains both selected roots"),
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
    )
    .with_generation(generation)
}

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

fn restore_prevalidated_seq_trace_receive(
    publication: PrevalidatedResidentSeqTraceReceivePublication,
) -> ResidentSeqTraceReceiveRecipe {
    let PrevalidatedResidentSeqTraceReceivePublication {
        generation,
        reservation,
        roots,
        plan,
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled receive trace retains its semantic plan"));
    ResidentSeqTraceReceiveRecipe::from_prepared_parts(
        roots.expect("an uninstalled receive trace retains both selected roots"),
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
    )
    .with_generation(generation)
}

impl PrevalidatedResidentStagedPublication {
    /// Recover the exact uninstalled producer entry.
    #[doc(hidden)]
    pub fn into_staged_entry(self) -> StagedEntry {
        match self {
            Self::Message(publication) => {
                let PrevalidatedResidentInboxPublication {
                    credit,
                    source,
                    payload: _,
                    token,
                    priority,
                    from,
                    _thread_bound: _,
                } = publication;
                StagedEntry::ResidentMessage(restore_prevalidated_message(
                    credit, source, token, priority, from,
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
            Self::CallTrace(publication) => {
                StagedEntry::ResidentCallTrace(restore_prevalidated_call_trace(publication))
            }
            Self::SendTrace(publication) => {
                StagedEntry::ResidentSendTrace(restore_prevalidated_send_trace(publication))
            }
            Self::SeqTraceSend(publication) => {
                StagedEntry::ResidentSeqTraceSend(restore_prevalidated_seq_trace_send(publication))
            }
            Self::ExitTrace(publication) => {
                StagedEntry::ResidentExitTrace(restore_prevalidated_exit_trace(publication))
            }
            Self::SeqTraceReceive(publication) => StagedEntry::ResidentSeqTraceReceive(
                restore_prevalidated_seq_trace_receive(publication),
            ),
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

impl PrevalidatedResidentInboxPublication {
    /// Install the coupled payload and label with a nonmoving owned fit or a
    /// complete-root guarded fallback.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            source,
            mut payload,
            mut token,
            priority,
            from,
            _thread_bound: _,
        } = self;
        let same_owner_arrival = match &source {
            ResidentStagedMessageSource::SameOwner(arrival) => Some(arrival.clone()),
            _ => None,
        };
        let retirement_incident = match source {
            ResidentStagedMessageSource::SameOwner(_) => {
                if !matches!(token, ResidentInboxMsgToken::Nil)
                    || heap.with_term_ref(payload, |_| ()).is_err()
                {
                    return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                }
                false
            }
            ResidentStagedMessageSource::ExactCurrent(cohort) => {
                let live_label = token.live_label_mut();
                let installer = match heap.prepare_fragment_root_install(lease, admit) {
                    Ok(installer) => installer,
                    Err(ProcessRegionFragmentInstallPreparationFailure::Inventory(failure)) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::Inventory(failure),
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::ExactCurrent(cohort),
                                token,
                                priority,
                                from,
                            ),
                        });
                    }
                    Err(
                        ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure,
                    ) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::ExactCurrent(cohort),
                                token,
                                priority,
                                from,
                            ),
                        });
                    }
                    Err(ProcessRegionFragmentInstallPreparationFailure::TermDomain(_)) => {
                        return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                    }
                };
                installer
                    .install_prepared_mailbox_cohort(cohort, &mut payload, live_label)
                    .map_err(ResidentInboxPublicationInstallFailure::Install)?
                    .retirement_incident
            }
            ResidentStagedMessageSource::Owned(roles) => {
                let mut roles = Some(roles);
                let owner_nil = heap.nil();
                let mut outputs = [owner_nil; 2];
                let root_count = 1 + usize::from(token.live_label().is_some());
                let commit = match heap.try_install_nonmoving_owned_inbox_batch(
                    lease,
                    &mut roles,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    &mut outputs[..root_count],
                ) {
                    Ok(Ok(Some(commit))) => commit,
                    Ok(Ok(None)) => {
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
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::Inventory(failure),
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::Owned(
                                    roles.expect("inventory rejection retains the owned source"),
                                ),
                                token,
                                priority,
                                from,
                            ),
                        });
                    }
                    Err(
                        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
                    ) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::Owned(
                                    roles.expect("scratch rejection retains the owned source"),
                                ),
                                token,
                                priority,
                                from,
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
                        return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                    }
                };
                        installer
                            .install_import_batch()
                            .map_err(ResidentInboxPublicationInstallFailure::Install)?
                    }
                    Err(_) => {
                        return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                    }
                    Ok(Err(failure)) => {
                        return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                    }
                };
                payload = outputs[0];
                if let Some(label) = token.live_label_mut() {
                    *label = outputs[1];
                }
                commit.retirement_incident
            }
        };
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: payload,
                    token,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: Some(from),
                event_generation: None,
                same_owner_arrival,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSystemTaskReplyPublication {
    /// Build and install one reply under the requester's complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "a system-task reply cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentCallTracePublication {
    /// Build and install one call event under the tracer's complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            mut roots,
            mut plan,
            tracee,
            timestamp,
            shape,
            mut output,
            _thread_bound: _,
        } = self;
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut roots,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryCallTrace {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: ResidentCallTraceRecipe::from_prepared_parts(
                        roots
                            .take()
                            .expect("an uninstalled call-trace event retains its roots"),
                        tracee,
                        timestamp,
                        shape,
                    ),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            ) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryCallTrace {
                    failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                    recipe: ResidentCallTraceRecipe::from_prepared_parts(
                        roots
                            .take()
                            .expect("an uninstalled call-trace event retains its roots"),
                        tracee,
                        timestamp,
                        shape,
                    ),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::CallTracePreparation);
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
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "a call trace cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentExitTracePublication {
    /// Build and install one exit event under the tracer's complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "an exit trace cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSendTracePublication {
    /// Build and install one ordinary send event under the tracer inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            mut roots,
            mut plan,
            tracee,
            target,
            operation,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let restore = |roots: Vec<OwnedTerm>| {
            ResidentSendTraceRecipe::from_prepared_parts(
                roots,
                tracee.clone(),
                target.clone(),
                operation,
                timestamp,
            )
        };
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut roots,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetrySendTrace {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: restore(roots.expect("inventory rejection retains the send root")),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            ) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetrySendTrace {
                    failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                    recipe: restore(roots.expect("scratch rejection retains the send root")),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => return Err(ResidentInboxPublicationInstallFailure::SendTracePreparation),
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
        built.publish_into(&mut output);
        let InboxMessageInsertionReservation {
            mut credit,
            token,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "a send trace cannot use DOWN metadata"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSeqTraceSendPublication {
    /// Build and install one sequential SEND under the tracer inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            generation,
            reservation,
            mut roots,
            mut plan,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let restore = |roots: Vec<OwnedTerm>| {
            ResidentSeqTraceSendRecipe::from_prepared_parts(
                roots,
                last_count,
                serial,
                sender.clone(),
                receiver.clone(),
                timestamp,
            )
            .with_generation(generation.clone())
        };
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut roots,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetrySeqTraceSend {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: restore(roots.expect("inventory rejection retains seq SEND roots")),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            ) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetrySeqTraceSend {
                    failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                    recipe: restore(roots.expect("scratch rejection retains seq SEND roots")),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => return Err(ResidentInboxPublicationInstallFailure::SeqTraceSendPreparation),
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
        built.publish_into(&mut output);
        let InboxMessageInsertionReservation {
            mut credit,
            token,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "a seq SEND cannot use DOWN metadata"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: None,
                event_generation: generation,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSeqTraceReceivePublication {
    /// Build and install one receive event under the tracer's complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
            generation,
            reservation,
            mut roots,
            mut plan,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let restore = |roots: Vec<OwnedTerm>| {
            ResidentSeqTraceReceiveRecipe::from_prepared_parts(
                roots,
                last_count,
                serial,
                sender.clone(),
                receiver.clone(),
                timestamp,
            )
            .with_generation(generation.clone())
        };
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut roots,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySeqTraceReceive {
                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                        recipe: restore(
                            roots.expect("inventory rejection retains both receive-trace roots"),
                        ),
                    },
                );
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            ) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySeqTraceReceive {
                        failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                        recipe: restore(
                            roots.expect("scratch rejection retains both receive-trace roots"),
                        ),
                    },
                );
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::SeqTraceReceivePreparation);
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
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "a receive trace cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                },
                priority,
                from: None,
                event_generation: generation,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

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

    #[allow(
        clippy::result_large_err,
        reason = "rooted rejection returns the original prepared publication without another allocation"
    )]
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

impl PrevalidatedResidentSignalPublication {
    /// Install zero, one, or two signal roles under one complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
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
                ResidentSignalOwnedRoots::Batch(roles) => {
                    let mut roles = Some(roles);
                    let commit = match heap.try_install_nonmoving_owned_inbox_batch(
                        lease,
                        &mut roles,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                    ) {
                        Ok(Ok(Some(commit))) => commit,
                        Ok(Ok(None)) => {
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
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::Inventory(failure),
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    roles.take().map(ResidentSignalOwnedRoots::Batch),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    roles.take().map(ResidentSignalOwnedRoots::Batch),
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
                            installer
                                .install_import_batch()
                                .map_err(ResidentInboxPublicationInstallFailure::Install)?
                        }
                        Err(_) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                        Ok(Err(failure)) => {
                            return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                        }
                    };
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

/// Failure to make one resident mailbox publication allocation-complete.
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
    /// The copied arrival no longer names this inbox's installed root slot.
    StaleSameOwner {
        /// Original rootless arrival locator, available for contained retirement.
        message: ResidentStagedMessage,
    },
}

impl ResidentInboxPublicationPreparationError {
    /// Recover the exact unconsumed staged owner.
    #[doc(hidden)]
    pub fn into_message(self) -> ResidentStagedMessage {
        match self {
            Self::Reservation { message, .. }
            | Self::Allocation { message, .. }
            | Self::CounterOverflow { message }
            | Self::StaleSameOwner { message } => message,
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
    /// A queued or accepted receiver-local BEAM message payload.
    Message,
    /// The arbitrary label carried by a live sequential-trace token.
    SeqTraceLabel,
    /// Abnormal exit reason retained by an accepted signal.
    SignalExitReason,
    /// Sequential-trace label retained by an accepted exit signal.
    SignalSeqTraceLabel,
    /// Custom first element retained by an accepted monitor-down signal.
    SignalDownTag,
    /// Monitor-down reason retained by an accepted signal.
    SignalDownReason,
    /// Opaque request identifier retained by an accepted system task.
    SignalSystemTaskRequestId,
    /// Alias-message payload retained by an accepted signal.
    SignalAliasMessage,
    /// Sequential-trace label retained by an accepted alias message.
    SignalAliasSeqTraceLabel,
}

const fn inbox_signal_root_kind(kind: SignalExecutionRootKind) -> InboxRootKind {
    match kind {
        SignalExecutionRootKind::ExitReason => InboxRootKind::SignalExitReason,
        SignalExecutionRootKind::SeqTraceLabel => InboxRootKind::SignalSeqTraceLabel,
        SignalExecutionRootKind::DownTag => InboxRootKind::SignalDownTag,
        SignalExecutionRootKind::DownReason => InboxRootKind::SignalDownReason,
        SignalExecutionRootKind::SystemTaskRequestId => InboxRootKind::SignalSystemTaskRequestId,
        SignalExecutionRootKind::AliasMessage => InboxRootKind::SignalAliasMessage,
        SignalExecutionRootKind::AliasSeqTraceLabel => InboxRootKind::SignalAliasSeqTraceLabel,
    }
}

/// Proof that one inbox traversal classified every message holder slot.
///
/// Only [`Inbox::visit_roots_mut`] can mint this token. That visitor enumerates
/// resident payloads, live labels, and signal roots in both message lanes. It
/// verifies the complete root count before collection uses this proof.
#[doc(hidden)]
pub struct InboxFragmentRootAuthority {
    _private: (),
}

impl InboxFragmentRootAuthority {
    /// Retain the exhaustive inbox proof through collection.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// One element of cross-owner arrival staging.
///
/// Distinct from [`InboxEntry`] (the inner arrival-ordered deque element)
/// because the staging buffer must remember whether a cross-scheduler message
/// requests EEP-76 priority. The inbox stores accepted priority messages in
/// `priority_messages` and ordinary messages in `entries`, with no per-entry
/// priority tag. A staged message has not entered either lane, so it carries
/// its priority intent until the owning scheduler publishes it.
///
/// The overwhelming common case (`stage_message`, an ordinary cross-scheduler
/// send) sets `priority: false`; only an `erlang:send(PrioAlias, Msg,
/// [priority])` that resolves to a sibling scheduler stages `priority: true`.
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub enum StagedEntry {
    /// One opaque migration message plan. Payload, optional label, token
    /// metadata, and priority intent have one move-only owner.
    ResidentMessage(ResidentStagedMessage),
    /// One destination-built system-task reply message.
    ResidentSystemTaskReply(ResidentSystemTaskReplyRecipe),
    /// One destination-built selected call-trace message.
    ResidentCallTrace(ResidentCallTraceRecipe),
    /// One destination-built selected ordinary send-trace message.
    ResidentSendTrace(ResidentSendTraceRecipe),
    /// One destination-built selected sequential SEND event.
    ResidentSeqTraceSend(ResidentSeqTraceSendRecipe),
    /// One destination-built selected process-exit trace message.
    ResidentExitTrace(ResidentExitTraceRecipe),
    /// One destination-built sequential-trace receive event.
    ResidentSeqTraceReceive(ResidentSeqTraceReceiveRecipe),
    /// One selected request and its allocation-complete false reply.
    ///
    /// The fallback remains paired with the admitted stable entry until the
    /// request enters the resident inbox. Queued and pending process state is
    /// authoritative after that handoff.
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
#[doc(hidden)]
pub struct RetiredSelectedSystemTaskRequest {
    failure: Option<crate::PreparedResidentSignalDelivery>,
    source_drop: std::thread::Result<()>,
}

/// One selected liveness request retired before target-inbox installation.
#[doc(hidden)]
pub struct RetiredSelectedProcessLivenessRequest {
    reply: crate::PreparedResidentSignalDelivery,
    source_drop: std::thread::Result<()>,
}

/// One selected introspection request retired before target-inbox installation.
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
#[doc(hidden)]
pub struct SelectedIntrospectSourceRetirement {
    items: dreamvm_resources::IntrospectItems,
}

impl SelectedIntrospectSourceRetirement {
    /// Attempt this source destruction once and retain any panic as data.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.items)))
    }
}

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

/// Rootless queued relationship operation retained for selected owner exit.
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

impl SelectedQueuedExitRelationship {
    fn from_signal(signal: &Signal) -> Option<Self> {
        match signal {
            Signal::Link { from, .. } => Some(Self::Link { from: from.clone() }),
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedQueuedExitSystemTask {
    pub(crate) request_id: ExecutionWord,
    pub(crate) requester: dreamvm_term::Pid,
    pub(crate) kind: SystemTaskKind,
}

/// Arrival-order publication recipe for queued owner-exit request failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedQueuedExitReplyOrder {
    /// One rooted public `SystemTask` failure occupies this position.
    SystemTask,
    /// One rootless liveness or internal CPC failure occupies this position.
    ProcessLiveness,
}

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

impl StagedEntry {
    /// Whether this selected stable entry is one direct untrappable kill.
    fn is_high_priority_signal(&self) -> bool {
        match self {
            Self::Signal(signal) | Self::ResidentSystemTaskRequest { signal, .. } => {
                signal.is_high_priority()
            }
            Self::ResidentMessage(_)
            | Self::ResidentSystemTaskReply(_)
            | Self::ResidentCallTrace(_)
            | Self::ResidentSendTrace(_)
            | Self::ResidentSeqTraceSend(_)
            | Self::ResidentExitTrace(_)
            | Self::ResidentSeqTraceReceive(_) => false,
        }
    }

    /// Rejoin a retryable request recipe with its durable false reply.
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
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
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

    /// Recover both preadmitted replies when a suspension target route closes.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_process_suspension_request(
        self,
    ) -> Result<
        (
            Option<crate::PreparedResidentSignalDelivery>,
            crate::PreparedResidentSignalDelivery,
        ),
        Self,
    > {
        if !matches!(&self, StagedEntry::Signal(signal)
            if matches!(&signal.0, StagedSignalKind::ProcessSuspensionRequest { .. }))
        {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("selected suspension retirement retains its signal");
        };
        let StagedSignalKind::ProcessSuspensionRequest {
            reply, tag_reply, ..
        } = signal.0
        else {
            unreachable!("selected suspension retirement retains its exact purpose");
        };
        Ok((tag_reply, reply))
    }

    /// Retire an admitted liveness request and recover its false reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_process_liveness_request(
        self,
    ) -> Result<RetiredSelectedProcessLivenessRequest, Self> {
        if !matches!(
            &self,
            StagedEntry::Signal(signal)
                if matches!(
                    &signal.0,
                    StagedSignalKind::GroupLeaderRequest { .. } | StagedSignalKind::ProcessBooleanQuery { .. } | StagedSignalKind::ProcessFlagRequest { .. } | StagedSignalKind::ResetSeqTrace { .. } | StagedSignalKind::NativeInfoRequest { .. }
                        | StagedSignalKind::InternalSystemTask { .. }
                )
        ) {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("liveness retirement preclassified one signal entry")
        };
        let reply = match signal.0 {
            StagedSignalKind::GroupLeaderRequest { reply, .. }
            | StagedSignalKind::ProcessBooleanQuery { reply, .. }
            | StagedSignalKind::ProcessFlagRequest { reply, .. }
            | StagedSignalKind::ResetSeqTrace { reply }
            | StagedSignalKind::NativeInfoRequest { reply }
            | StagedSignalKind::InternalSystemTask { reply, .. } => reply,
            _ => unreachable!("boolean request retirement preclassified its exact variant"),
        };
        Ok(RetiredSelectedProcessLivenessRequest {
            reply,
            source_drop: Ok(()),
        })
    }

    /// Retire an admitted introspection request and recover its default reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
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
            Self::ResidentMessage(message) => {
                let _: &ResidentStagedMessage = message;
            }

            Self::ResidentSystemTaskReply(recipe) => {
                let _: &ResidentSystemTaskReplyRecipe = recipe;
            }

            Self::ResidentCallTrace(recipe) => {
                let _: &ResidentCallTraceRecipe = recipe;
            }

            Self::ResidentSendTrace(recipe) => {
                let _: &ResidentSendTraceRecipe = recipe;
            }

            Self::ResidentSeqTraceSend(recipe) => {
                let _: &ResidentSeqTraceSendRecipe = recipe;
            }

            Self::ResidentExitTrace(recipe) => {
                let _: &ResidentExitTraceRecipe = recipe;
            }

            Self::ResidentSeqTraceReceive(recipe) => {
                let _: &ResidentSeqTraceReceiveRecipe = recipe;
            }

            Self::ResidentSystemTaskRequest { signal, failure } => {
                let _: *const Box<StagedSignal> = signal;
                let _: &Option<Box<crate::PreparedResidentSignalDelivery>> = failure;
            }
            Self::Signal(signal) => {
                let _: *const Box<StagedSignal> = signal;
            }
        }

        let _: fn(&StagedSignal) = StagedSignal::assert_detached_root_contract;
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
#[derive(Debug)]
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub enum ResidentStagedSignal {
    /// A term-bearing purpose requiring the complete heap transaction.
    Recipe(ResidentSignalPublicationRecipe),
    /// A term-free relationship or control signal.
    Identity(Signal),
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
enum StagedSignalKind {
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
        trace_inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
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

    SelectedTraceChange {
        request: crate::SelectedTraceChangeRequest,
    },

    GroupLeaderRequest {
        new_leader: dreamvm_term::Pid,
        reply: crate::PreparedResidentSignalDelivery,
    },

    Resident(ResidentSignalPublicationRecipe),

    ResetSeqTrace {
        reply: crate::PreparedResidentSignalDelivery,
    },

    NativeInfoRequest {
        reply: crate::PreparedResidentSignalDelivery,
    },

    NativeInfoReply {
        fence: crate::process_bif::SelectedNativeInfoReplyFence,
    },

    ProcessBooleanQuery {
        query: crate::signal_queue::ProcessBooleanQuery,
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Change save-calls under the original ordered target owner.
    ProcessFlagRequest {
        /// Valid depth, or an ordered invalid request that replies badarg.
        save_calls: Option<usize>,
        /// Preadmitted ordinary reference-tagged reply, defaulting to badarg.
        reply: crate::PreparedResidentSignalDelivery,
    },

    RecipientTimerArm {
        deadline: u64,
        payload: dreamvm_term::OwnedTerm,
        kind: dreamvm_timer::DeliveryKind,
        ack: dreamvm_resources::SelectedTimerArmAck,
    },
    ProcessSuspensionRequest {
        requester: dreamvm_term::Pid,
        control: crate::signal_queue::ProcessSuspensionControl,
        reply: crate::PreparedResidentSignalDelivery,
        tag_reply: Option<crate::PreparedResidentSignalDelivery>,
    },

    SuspendTargetGone {
        target: dreamvm_term::Pid,
    },

    ProcessSuspensionReply {
        target: dreamvm_term::Pid,
        control: crate::signal_queue::ProcessSuspensionControl,
        fence: dreamvm_resources::ProcessSuspensionReplyFence,
    },

    ProcessLivenessReply {
        fence: dreamvm_resources::ProcessLivenessReplyFence,
    },

    InternalSystemTask {
        kind: SystemTaskKind,
        reply: crate::PreparedResidentSignalDelivery,
    },

    IntrospectRequest {
        items: dreamvm_resources::IntrospectItems,
        reply: crate::PreparedResidentSignalDelivery,
        observe_self_as_running: bool,
    },

    IntrospectReply {
        fence: dreamvm_resources::ResidentIntrospectReplyFence,
    },

    PrimitivePortConnectGrant {
        /// Same original weak provider permission, graph credit and completion.
        grant: dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
    },
    InetControlOwnerGrant {
        grant: dreamvm_resources::inet_control::SelectedInetControlGrant,
    },
    DeferredMessage {
        id: u64,
    },
}

impl StagedSignalKind {
    fn assert_detached_root_contract(&self) {
        match self {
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
            Self::Link {
                from,
                trace_inheritance,
            } => {
                let _: &dreamvm_term::Pid = from;
                let _: &Option<dreamvm_trace::registry::SelectedLinkTraceInheritance> =
                    trace_inheritance;
            }
            Self::Unlink { from, id } | Self::UnlinkAck { from, id } => {
                let _: &dreamvm_term::Pid = from;
                let _: &u64 = id;
            }
            Self::SetGroupLeader { new_leader } => {
                let _: &dreamvm_term::Pid = new_leader;
            }

            Self::Resident(recipe) => {
                let _: &ResidentSignalPublicationRecipe = recipe;
            }

            Self::SelectedTraceChange { request } => {
                let _: &crate::SelectedTraceChangeRequest = request;
            }
            Self::GroupLeaderRequest { reply, .. }
            | Self::ProcessBooleanQuery { reply, query: _ }
            | Self::ProcessFlagRequest { reply, .. }
            | Self::ResetSeqTrace { reply }
            | Self::NativeInfoRequest { reply } => {
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }

            Self::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            } => {
                let _: &u64 = deadline;
                let _: &dreamvm_term::OwnedTerm = payload;
                let _: &dreamvm_timer::DeliveryKind = kind;
                let _: &dreamvm_resources::SelectedTimerArmAck = ack;
            }
            Self::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            } => {
                let _: &dreamvm_term::Pid = requester;
                let _: &crate::signal_queue::ProcessSuspensionControl = control;
                let _: &crate::PreparedResidentSignalDelivery = reply;
                let _: &Option<crate::PreparedResidentSignalDelivery> = tag_reply;
            }

            Self::SuspendTargetGone { target } => {
                let _: &dreamvm_term::Pid = target;
            }

            Self::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => {
                let _: &dreamvm_term::Pid = target;
                let _: &crate::signal_queue::ProcessSuspensionControl = control;
                let _: &dreamvm_resources::ProcessSuspensionReplyFence = fence;
            }

            Self::NativeInfoReply { fence } => {
                let _: &crate::process_bif::SelectedNativeInfoReplyFence = fence;
            }

            Self::ProcessLivenessReply { fence } => {
                let _: &dreamvm_resources::ProcessLivenessReplyFence = fence;
            }

            Self::InternalSystemTask { kind, reply } => {
                let _: &SystemTaskKind = kind;
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }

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

            Self::IntrospectReply { fence } => {
                let _: &dreamvm_resources::ResidentIntrospectReplyFence = fence;
            }

            Self::PrimitivePortConnectGrant { grant } => {
                let _: &dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant = grant;
            }
            Self::InetControlOwnerGrant { grant } => {
                let _: &dreamvm_resources::inet_control::SelectedInetControlGrant = grant;
            }
            Self::DeferredMessage { id } => {
                let _: &u64 = id;
            }
        }

        let _: fn(&MonitorObject) = MonitorObject::assert_gc_field_contract;
        let _: fn(&StagedSystemTaskKind) = StagedSystemTaskKind::assert_detached_root_contract;
    }
}

impl StagedSignal {
    fn assert_detached_root_contract(&self) {
        let Self(kind) = self;
        let _: &StagedSignalKind = kind;
        let _: fn(&StagedSignalKind) = StagedSignalKind::assert_detached_root_contract;
    }

    fn from_resident_recipe(recipe: ResidentSignalPublicationRecipe) -> Self {
        Self(StagedSignalKind::Resident(recipe))
    }

    /// Reconstitute one temporarily blocked owner-side recipe at producer
    /// front. Only the scheduler's guarded consumer may call this after a
    /// retryable destination rejection.
    #[doc(hidden)]
    pub fn from_resident_recipe_for_scheduler(recipe: ResidentSignalPublicationRecipe) -> Self {
        Self::from_resident_recipe(recipe)
    }

    /// Recover either the opaque resident recipe or one structurally term-free
    /// signal. The selected staging enum contains no raw term-bearing arm.
    #[doc(hidden)]
    pub fn into_resident_signal(self) -> ResidentStagedSignal {
        match self.0 {
            StagedSignalKind::Resident(recipe) => ResidentStagedSignal::Recipe(recipe),
            StagedSignalKind::ResetSeqTrace { reply } => {
                ResidentStagedSignal::Identity(Signal::ResetSeqTrace { reply })
            }
            StagedSignalKind::SelectedTraceChange { request } => {
                ResidentStagedSignal::Identity(Signal::SelectedTraceChange { request })
            }
            StagedSignalKind::GroupLeaderRequest { new_leader, reply } => {
                ResidentStagedSignal::Identity(Signal::GroupLeaderRequest { new_leader, reply })
            }
            StagedSignalKind::ProcessBooleanQuery { query, reply } => {
                ResidentStagedSignal::Identity(Signal::ProcessBooleanQuery { query, reply })
            }
            StagedSignalKind::ProcessFlagRequest { save_calls, reply } => {
                ResidentStagedSignal::Identity(Signal::ProcessFlagRequest { save_calls, reply })
            }
            StagedSignalKind::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            } => ResidentStagedSignal::Identity(Signal::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            }),
            StagedSignalKind::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            } => ResidentStagedSignal::Identity(Signal::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            }),

            StagedSignalKind::SuspendTargetGone { target } => {
                ResidentStagedSignal::Identity(Signal::SuspendTargetGone { target })
            }

            StagedSignalKind::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => ResidentStagedSignal::Identity(Signal::ProcessSuspensionReply {
                target,
                control,
                fence,
            }),

            StagedSignalKind::NativeInfoRequest { reply } => {
                ResidentStagedSignal::Identity(Signal::NativeInfoRequest { reply })
            }

            StagedSignalKind::NativeInfoReply { fence } => {
                ResidentStagedSignal::Identity(Signal::NativeInfoReply { fence })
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
            StagedSignalKind::PrimitivePortConnectGrant { grant } => {
                ResidentStagedSignal::Identity(Signal::PrimitivePortConnectGrant { grant })
            }
            StagedSignalKind::InetControlOwnerGrant { grant } => {
                ResidentStagedSignal::Identity(Signal::InetControlOwnerGrant { grant })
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
            StagedSignalKind::Link {
                from,
                trace_inheritance,
            } => ResidentStagedSignal::Identity(Signal::Link {
                from,
                trace_inheritance,
            }),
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
            Signal::Link {
                from,
                trace_inheritance,
            } => StagedSignalKind::Link {
                from,
                trace_inheritance,
            },
            Signal::Unlink { from, id } => StagedSignalKind::Unlink { from, id },
            Signal::UnlinkAck { from, id } => StagedSignalKind::UnlinkAck { from, id },
            Signal::SetGroupLeader { new_leader } => {
                StagedSignalKind::SetGroupLeader { new_leader }
            }
            Signal::ResetSeqTrace { reply } => StagedSignalKind::ResetSeqTrace { reply },
            Signal::SelectedTraceChange { request } => {
                StagedSignalKind::SelectedTraceChange { request }
            }
            Signal::GroupLeaderRequest { new_leader, reply } => {
                StagedSignalKind::GroupLeaderRequest { new_leader, reply }
            }
            Signal::ProcessBooleanQuery { query, reply } => {
                StagedSignalKind::ProcessBooleanQuery { query, reply }
            }
            Signal::ProcessFlagRequest { save_calls, reply } => {
                StagedSignalKind::ProcessFlagRequest { save_calls, reply }
            }
            Signal::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            } => StagedSignalKind::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            },
            Signal::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            } => StagedSignalKind::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            },

            Signal::SuspendTargetGone { target } => StagedSignalKind::SuspendTargetGone { target },

            Signal::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => StagedSignalKind::ProcessSuspensionReply {
                target,
                control,
                fence,
            },

            Signal::NativeInfoRequest { reply } => StagedSignalKind::NativeInfoRequest { reply },

            Signal::NativeInfoReply { fence } => StagedSignalKind::NativeInfoReply { fence },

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
            Signal::PrimitivePortConnectGrant { grant } => {
                StagedSignalKind::PrimitivePortConnectGrant { grant }
            }
            Signal::InetControlOwnerGrant { grant } => {
                StagedSignalKind::InetControlOwnerGrant { grant }
            }
            Signal::DeferredMessage { id } => StagedSignalKind::DeferredMessage { id },
            Signal::ResidentSignalFold { .. } => {
                panic!("a process-owned signal-fold placeholder cannot cross owners")
            }
            Signal::Exit { .. }
            | Signal::PortExit { .. }
            | Signal::Down { .. }
            | Signal::TimeOffsetChange { .. }
            | Signal::SystemTask { .. }
            | Signal::AliasMsg { .. } => {
                panic!("a term-bearing signal requires typed detached staging")
            }
        })
    }
}

// ---------------------------------------------------------------------------
// ArrivalIngress and the default staging producer (ADR 0022, ADR 0043)
// ---------------------------------------------------------------------------

/// Thread-safe cross-owner arrival state for one process.
///
/// Under the selected profile, the stable `ArrivalCell` installs this
/// value lazily for routed multi-scheduler admission. One mutex owns staged
/// batches, accepted and observed frontiers, close, and wake state. A move-only
/// claim becomes one transport notice and then the process's resident drain
/// claim. The guarded `Action` consumer creates resident words only through the
/// exact destination heap transaction. Selected movement refuses an installed
/// ingress until owner-granted transfer owns restamping and the ordering fence.
/// A single-scheduler VM retains the same batch in an owner-local claim and
/// does not install this value.
///
/// Its mutex
/// protects the legacy staging vector, and `Inbox::ingest` is the single
/// consumer. Every staged heap-carried value is detached from its sender in
/// both profiles.
pub struct ArrivalIngress {
    staged: Mutex<ArrivalIngressState>,

    quiesced: Condvar,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArrivalWakeState {
    Quiet(u64),
    Claimed(u64),
    Posted(u64),
    OwnerClaimed(u64),
    Terminal(u64),
}

impl ArrivalWakeState {
    const fn generation(self) -> u64 {
        match self {
            Self::Quiet(generation)
            | Self::Claimed(generation)
            | Self::Posted(generation)
            | Self::OwnerClaimed(generation)
            | Self::Terminal(generation) => generation,
        }
    }
}

struct ArrivalIngressState {
    queue: OwnedBatchQueue<StagedEntry>,
    batch: Option<OwnedBatchDrain<StagedEntry>>,
    borrowed: usize,
    accepted: u64,
    observed: u64,
    messages: usize,
    signals: usize,
    high_priority_signals: usize,
    system_task_requests: usize,
    closed: bool,
    owner_transfer: bool,
    wake: ArrivalWakeState,
}

impl ArrivalIngressState {
    const fn new(closed: bool) -> Self {
        Self {
            queue: OwnedBatchQueue::new(),
            batch: None,
            borrowed: 0,
            accepted: 0,
            observed: 0,
            messages: 0,
            signals: 0,
            high_priority_signals: 0,
            system_task_requests: 0,
            closed,
            owner_transfer: false,
            wake: if closed {
                ArrivalWakeState::Terminal(0)
            } else {
                ArrivalWakeState::Quiet(0)
            },
        }
    }

    fn retained_len(&self) -> usize {
        self.queue.len() + self.batch.as_ref().map_or(0, OwnedBatchDrain::len) + self.borrowed
    }

    fn assert_invariants(&self) {
        let retained = u64::try_from(self.retained_len())
            .ok()
            .and_then(|retained| self.observed.checked_add(retained))
            .expect("arrival ingress frontier fits u64");
        assert_eq!(self.accepted, retained);
        if matches!(self.wake, ArrivalWakeState::Terminal(_)) {
            assert!(self.closed);
        }
        if self.closed
            && self.retained_len() == 0
            && !matches!(self.wake, ArrivalWakeState::OwnerClaimed(_))
        {
            assert!(matches!(self.wake, ArrivalWakeState::Terminal(_)));
        }
    }
}

impl std::ops::Deref for ArrivalIngressState {
    type Target = OwnedBatchQueue<StagedEntry>;

    fn deref(&self) -> &Self::Target {
        &self.queue
    }
}

impl std::ops::DerefMut for ArrivalIngressState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.queue
    }
}

/// Move-only authority to publish the sole notice for one nonquiet ingress.
#[doc(hidden)]
pub struct ArrivalWakeClaim {
    ingress: Arc<ArrivalIngress>,
    generation: u64,
}

/// Move-only owner authority carried by the resident from notice admission
/// through the exact `RunLease` which drains the corresponding FIFO batch.
#[doc(hidden)]
struct RoutedArrivalOwnerState {
    ingress: Arc<ArrivalIngress>,
    generation: u64,
    route: crate::ResolvedPidRoute,
    action: PreparedArrivalOwnerAction,
}

/// Move-only routed owner whose storage was admitted before publication.
#[doc(hidden)]
pub struct RoutedArrivalOwnerClaim {
    owner: ArrivalOwnerClaim,
}

/// Empty storage admitted before any accepted source changes its owner.
pub(crate) struct PreparedArrivalOwnerClaimStorage(Box<[Option<ArrivalOwnerClaimKind>; 1]>);

#[cfg(test)]
std::thread_local! {
    static FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

impl PreparedArrivalOwnerClaimStorage {
    pub(crate) fn try_new() -> Result<Self, ()> {
        #[cfg(test)]
        if FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.replace(false)) {
            return Err(());
        }
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        if storage.capacity() != 1 {
            return Err(());
        }
        storage.push(None);
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted arrival claim retains one slot"));
        Ok(Self(storage))
    }

    fn install(mut self, kind: ArrivalOwnerClaimKind) -> ArrivalOwnerClaim {
        assert!(self.0[0].is_none());
        self.0[0] = Some(kind);
        ArrivalOwnerClaim { storage: self }
    }
}

/// Sole cold storage for an owner-local arrival frontier.
/// Allocation-complete storage for an existing owner-local arrival purpose.
/// It retains no signal, resident word, or alternate target membership.
#[doc(hidden)]
pub struct PreparedOwnerLocalArrivalStorage {
    storage: PreparedArrivalOwnerClaimStorage,
    state: OwnerLocalArrivalState,
}

/// The bounded storage for an owner-local arrival could not be admitted.
#[derive(Debug)]
#[doc(hidden)]
pub struct PreparedOwnerLocalArrivalStorageError;

impl PreparedOwnerLocalArrivalStorage {
    /// Admit the bounded storage for one owner-local arrival before publication.
    ///
    /// # Errors
    /// Returns when either bounded backing allocation is refused.
    #[doc(hidden)]
    pub fn try_new() -> Result<Self, PreparedOwnerLocalArrivalStorageError> {
        Ok(Self {
            storage: PreparedArrivalOwnerClaimStorage::try_new()
                .map_err(|()| PreparedOwnerLocalArrivalStorageError)?,
            state: OwnerLocalArrivalState::try_new()
                .map_err(|()| PreparedOwnerLocalArrivalStorageError)?,
        })
    }
}

struct OwnerLocalArrivalState(Box<[ArrivalIngressState; 1]>);

impl OwnerLocalArrivalState {
    fn try_new() -> Result<Self, ()> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        // Conversion must not shrink or allocate after admission.
        if storage.capacity() != 1 {
            return Err(());
        }
        storage.push(ArrivalIngressState::new(false));
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted arrival state retains one slot"));
        Ok(Self(storage))
    }
}

impl std::ops::Deref for OwnerLocalArrivalState {
    type Target = ArrivalIngressState;

    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl std::ops::DerefMut for OwnerLocalArrivalState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

/// Sole selected arrival authority retained by one resident until its next
/// Action drain.
///
/// Routed arrivals keep the immutable cross-scheduler ingress claim. A
/// routes-disabled single-scheduler VM keeps the already prepared batch
/// in one fallibly admitted cold state instead, so local delivery installs
/// neither a shared route nor an `Arc<Mutex<_>>` producer.
#[doc(hidden)]
enum ArrivalOwnerClaimKind {
    Routed(RoutedArrivalOwnerState),
    OwnerLocal {
        target: dreamvm_term::Pid,
        state: OwnerLocalArrivalState,
    },
}

#[doc(hidden)]
pub struct ArrivalOwnerClaim {
    storage: PreparedArrivalOwnerClaimStorage,
}

/// Sole consumer fence while the exact resident changes physical owner.
///
/// Producers continue appending to the canonical ingress. The integrator must
/// retain this fence until the resident and its claim are seated and restamped.
#[doc(hidden)]
#[must_use = "retain the fence through exact route and resident publication"]
pub struct ArrivalOwnerTransferFence {
    ingress: Arc<ArrivalIngress>,
    armed: bool,
}

impl ArrivalOwnerTransferFence {
    pub(crate) fn matches(&self, ingress: &Arc<ArrivalIngress>) -> bool {
        self.armed && Arc::ptr_eq(&self.ingress, ingress)
    }

    pub(crate) fn finish(
        &mut self,
        route: crate::ResolvedPidRoute,
        owner: Option<&mut ArrivalOwnerClaim>,
    ) -> Result<(), ()> {
        if !route.same_arrival_ingress(&self.ingress) {
            return Err(());
        }
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.owner_transfer || state.borrowed != 0 {
            return Err(());
        }
        if let Some(owner) = owner {
            let Some(ArrivalOwnerClaimKind::Routed(held)) = owner.storage.0[0].as_mut() else {
                return Err(());
            };
            if !Arc::ptr_eq(&held.ingress, &self.ingress)
                || !matches!(state.wake, ArrivalWakeState::OwnerClaimed(generation) if generation == held.generation)
            {
                return Err(());
            }
            held.route = route.clone();
            held.action.route = route;
        } else if matches!(state.wake, ArrivalWakeState::OwnerClaimed(_)) {
            return Err(());
        }
        state.owner_transfer = false;
        self.armed = false;
        Ok(())
    }
}

impl Drop for ArrivalOwnerTransferFence {
    fn drop(&mut self) {
        if self.armed {
            self.ingress
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .owner_transfer = false;
        }
    }
}

/// Exact-route proof that one live resident owns an `Action` seat.
///
/// The Store reserves the seat's capacity when it seats the resident. This
/// token carries no allocation reservation of its own; it proves which route
/// may consume that seating-time capacity after arrival is durable.
#[doc(hidden)]
pub struct PreparedArrivalOwnerAction {
    route: crate::ResolvedPidRoute,
}

impl PreparedArrivalOwnerAction {
    pub(crate) fn new(route: crate::ResolvedPidRoute) -> Self {
        Self { route }
    }

    #[must_use]
    pub fn route(&self) -> &crate::ResolvedPidRoute {
        &self.route
    }
}

impl ArrivalOwnerClaim {
    pub(crate) fn seal_admission(&mut self) {
        self.with_state(|state| {
            state.closed = true;
            state.assert_invariants();
        });
    }

    /// Whether this claimed ingress has accepted work not yet folded by its
    /// resident owner.
    #[must_use]
    pub fn has_staged(&self) -> bool {
        self.inspect_state(|state| state.accepted != state.observed)
    }

    /// Accepted messages not yet folded by the resident owner.
    #[must_use]
    pub fn pending_message_len(&self) -> usize {
        self.inspect_state(|state| state.messages)
    }

    /// Accepted signals not yet folded by the resident owner.
    #[must_use]
    pub fn pending_signal_len(&self) -> usize {
        self.inspect_state(|state| state.signals)
    }

    /// Whether the claimed ingress retains a high-priority signal.
    #[must_use]
    pub fn has_staged_high_priority_signal(&self) -> bool {
        self.inspect_state(|state| state.high_priority_signals != 0)
    }

    /// Whether the claimed ingress retains a resident system-task request.
    #[must_use]
    pub fn has_staged_resident_system_task_request(&self) -> bool {
        self.inspect_state(|state| state.system_task_requests != 0)
    }

    fn inspect_state<R>(&self, inspect: impl FnOnce(&ArrivalIngressState) -> R) -> R {
        match self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => {
                let state = claim
                    .ingress
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inspect(&state)
            }
            ArrivalOwnerClaimKind::OwnerLocal { state, .. } => inspect(state),
        }
    }

    fn with_state<R>(&mut self, update: impl FnOnce(&mut ArrivalIngressState) -> R) -> R {
        match self.storage.0[0]
            .as_mut()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => {
                let mut state = claim
                    .ingress
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                update(&mut state)
            }
            ArrivalOwnerClaimKind::OwnerLocal { state, .. } => update(state),
        }
    }

    fn generation(&self) -> u64 {
        match self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its admitted purpose")
        {
            ArrivalOwnerClaimKind::Routed(claim) => claim.generation,
            ArrivalOwnerClaimKind::OwnerLocal { state, .. } => state.wake.generation(),
        }
    }

    fn notify_quiesced(&self) {
        if let ArrivalOwnerClaimKind::Routed(claim) = self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its admitted purpose")
        {
            claim.ingress.quiesced.notify_all();
        }
    }

    pub(crate) fn new_owner_local(
        target: dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
    ) -> Result<Self, PreparedOwnerLocalArrivalBatch> {
        let prepared = match PreparedOwnerLocalArrivalStorage::try_new() {
            Ok(prepared) => prepared,
            Err(_) => return Err(batch),
        };
        Ok(Self::new_owner_local_prepared(target, batch, prepared))
    }

    pub(crate) fn new_owner_local_prepared(
        target: dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
        prepared: PreparedOwnerLocalArrivalStorage,
    ) -> Self {
        let PreparedOwnerLocalArrivalStorage { storage, mut state } = prepared;
        let exact_target = target.clone();
        state.wake = ArrivalWakeState::OwnerClaimed(1);
        let mut owner = storage.install(ArrivalOwnerClaimKind::OwnerLocal { target, state });
        owner
            .append_owner_local(&exact_target, batch)
            .unwrap_or_else(|_| panic!("a fresh local arrival owner accepts its first batch"));
        owner
    }

    pub(crate) fn can_append_owner_local(
        &self,
        target: &dreamvm_term::Pid,
        batch: &PreparedOwnerLocalArrivalBatch,
    ) -> bool {
        let ArrivalOwnerClaimKind::OwnerLocal {
            target: owner_target,
            state,
        } = self.storage.0[0]
            .as_ref()
            .expect("an owner claim retains its purpose")
        else {
            return false;
        };
        if owner_target != target || state.closed {
            return false;
        }
        assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(_)));
        assert!(
            state
                .accepted
                .checked_add(u64::try_from(batch.batch.len()).expect("arrival batch fits u64"))
                .is_some(),
            "arrival accepted frontier exhausted"
        );
        assert!(
            state.messages.checked_add(batch.messages).is_some(),
            "message count overflowed"
        );
        assert!(
            state.signals.checked_add(batch.signals).is_some(),
            "signal count overflowed"
        );
        assert!(
            state
                .high_priority_signals
                .checked_add(batch.high_priority_signals)
                .is_some(),
            "high-priority signal count overflowed"
        );
        assert!(
            state
                .system_task_requests
                .checked_add(batch.system_task_requests)
                .is_some(),
            "system-task request count overflowed"
        );
        true
    }

    pub(crate) fn append_owner_local(
        &mut self,
        target: &dreamvm_term::Pid,
        batch: PreparedOwnerLocalArrivalBatch,
    ) -> Result<(), PreparedOwnerLocalArrivalBatch> {
        let ArrivalOwnerClaimKind::OwnerLocal {
            target: owner_target,
            state,
        } = self.storage.0[0]
            .as_mut()
            .expect("an owner claim retains its admitted purpose")
        else {
            return Err(batch);
        };
        if owner_target != target {
            return Err(batch);
        }
        if state.closed {
            return Err(batch);
        }
        assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(_)));
        let accepted = state
            .accepted
            .checked_add(u64::try_from(batch.batch.len()).expect("arrival batch fits u64"))
            .expect("arrival accepted frontier exhausted");
        let messages = state
            .messages
            .checked_add(batch.messages)
            .expect("message count overflowed");
        let signals = state
            .signals
            .checked_add(batch.signals)
            .expect("signal count overflowed");
        let high_priority_signals = state
            .high_priority_signals
            .checked_add(batch.high_priority_signals)
            .expect("high-priority signal count overflowed");
        let system_task_requests = state
            .system_task_requests
            .checked_add(batch.system_task_requests)
            .expect("system-task request count overflowed");
        state.commit_prepared(batch.batch);
        state.accepted = accepted;
        state.messages = messages;
        state.signals = signals;
        state.high_priority_signals = high_priority_signals;
        state.system_task_requests = system_task_requests;
        state.assert_invariants();
        Ok(())
    }
}

impl RoutedArrivalOwnerClaim {
    fn state(&self) -> &RoutedArrivalOwnerState {
        let ArrivalOwnerClaimKind::Routed(state) = self.owner.storage.0[0]
            .as_ref()
            .expect("a routed claim retains its admitted purpose")
        else {
            unreachable!("a routed claim retains a routed purpose")
        };
        state
    }

    #[must_use]
    pub fn route(&self) -> &crate::ResolvedPidRoute {
        &self.state().route
    }

    #[must_use]
    pub fn action(&self) -> &PreparedArrivalOwnerAction {
        &self.state().action
    }
}

impl From<RoutedArrivalOwnerClaim> for ArrivalOwnerClaim {
    fn from(claim: RoutedArrivalOwnerClaim) -> Self {
        claim.owner
    }
}

/// Typed remote notice for one exact arrival-cell wake generation.
#[doc(hidden)]
pub struct ArrivalWakeNotice {
    route: crate::ResolvedPidRoute,
    claim: Option<ArrivalWakeClaim>,
    action: Option<PreparedArrivalOwnerAction>,
    storage: Option<PreparedArrivalOwnerClaimStorage>,
}

impl ArrivalWakeClaim {
    pub(crate) fn retire_claimed(&self) -> Vec<StagedEntry> {
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Claimed(generation) if generation == self.generation
        ) {
            return Vec::new();
        }
        state.closed = true;
        state.wake = ArrivalWakeState::Terminal(self.generation);
        let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
        retired.extend(state.queue.drain());
        state.observed = state.accepted;
        state.borrowed = 0;
        state.messages = 0;
        state.signals = 0;
        state.high_priority_signals = 0;
        state.system_task_requests = 0;
        state.assert_invariants();
        self.ingress.quiesced.notify_all();
        drop(state);
        retired
    }

    /// Publish this generation against the exact route which selected ingress.
    pub(crate) fn into_notice_recover(
        self,
        route: crate::ResolvedPidRoute,
        action: PreparedArrivalOwnerAction,
        storage: PreparedArrivalOwnerClaimStorage,
    ) -> Result<ArrivalWakeNotice, Self> {
        if action.route != route {
            return Err(self);
        }
        if !route.same_arrival_ingress(&self.ingress) {
            return Err(self);
        }
        let mut state = self
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Claimed(generation) if generation == self.generation
        ) {
            drop(state);
            return Err(self);
        }
        state.wake = ArrivalWakeState::Posted(self.generation);
        drop(state);
        Ok(ArrivalWakeNotice {
            route,
            claim: Some(self),
            action: Some(action),
            storage: Some(storage),
        })
    }
    pub(crate) fn into_notice(
        self,
        route: crate::ResolvedPidRoute,
        action: PreparedArrivalOwnerAction,
        storage: PreparedArrivalOwnerClaimStorage,
    ) -> Option<ArrivalWakeNotice> {
        match self.into_notice_recover(route, action, storage) {
            Ok(notice) => Some(notice),
            Err(claim) => {
                drop(claim.retire_claimed());
                None
            }
        }
    }
}

impl ArrivalWakeNotice {
    fn retire_posted(&mut self) -> Vec<StagedEntry> {
        let Some(claim) = self.claim.take() else {
            return Vec::new();
        };
        let mut state = claim
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.wake,
            ArrivalWakeState::Posted(generation) if generation == claim.generation
        ) {
            return Vec::new();
        }
        state.closed = true;
        state.wake = ArrivalWakeState::Terminal(claim.generation);
        let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
        retired.extend(state.queue.drain());
        state.observed = state.accepted;
        state.borrowed = 0;
        state.messages = 0;
        state.signals = 0;
        state.high_priority_signals = 0;
        state.system_task_requests = 0;
        state.assert_invariants();
        claim.ingress.quiesced.notify_all();
        drop(state);
        retired
    }

    /// Exact route which must still name the notice's stable arrival cell.
    #[must_use]
    pub fn route(&self) -> &crate::ResolvedPidRoute {
        &self.route
    }

    /// Restamp a posted notice onto a freshly classified route for the same
    /// immutable ingress cell.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "route rejection returns the exact posted notice and retained wake claim"
    )]
    pub fn restamp(mut self, route: crate::ResolvedPidRoute) -> Result<Self, Self> {
        let Some(claim) = self.claim.as_ref() else {
            return Err(self);
        };
        if !route.same_arrival_ingress(&claim.ingress)
            || route.key().pid() != self.route.key().pid()
        {
            return Err(self);
        }
        self.route = route;
        self.action
            .as_mut()
            .expect("a posted notice retains its Action proof")
            .route = self.route.clone();
        Ok(self)
    }

    /// Accept this exact posted generation for its resident owner.
    ///
    /// # Panics
    ///
    /// Panics if the validated notice loses its prepared action proof before
    /// transferring the posted generation to its resident owner, or if the
    /// caller uses this consuming adapter during an owner transfer.
    pub fn into_owner_claim(self) -> Option<RoutedArrivalOwnerClaim> {
        match self.into_owner_claim_recover() {
            Ok(owner) => Some(owner),
            Err(notice) => {
                assert!(
                    !notice.claim.as_ref().is_some_and(|claim| claim
                        .ingress
                        .staged
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .owner_transfer),
                    "a transferring owner requires recoverable notice admission"
                );
                None
            }
        }
    }

    /// Admit a posted notice, returning its exact sources while ownership is fenced.
    ///
    /// # Errors
    /// Returns the original notice for a fenced ingress or invalid exact claim.
    ///
    /// # Panics
    /// Panics if validated notice storage loses its prepared action or owner slot.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original posted notice"
    )]
    pub fn into_owner_claim_recover(mut self) -> Result<RoutedArrivalOwnerClaim, Self> {
        let Some(claim) = self.claim.as_ref() else {
            return Err(self);
        };
        let Some(action) = self.action.as_ref() else {
            return Err(self);
        };
        if action.route != self.route {
            return Err(self);
        }
        if !self.route.same_arrival_ingress(&claim.ingress) {
            return Err(self);
        }
        let mut state = claim
            .ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.owner_transfer {
            drop(state);
            return Err(self);
        }
        if !matches!(
            state.wake,
            ArrivalWakeState::Posted(generation) if generation == claim.generation
        ) {
            drop(state);
            return Err(self);
        }
        state.wake = ArrivalWakeState::OwnerClaimed(claim.generation);
        let generation = claim.generation;
        let ingress = Arc::clone(&claim.ingress);
        drop(state);
        self.claim.take();
        let action = self
            .action
            .take()
            .expect("a validated notice retains its Action proof");
        let storage = self
            .storage
            .take()
            .expect("a posted notice retains admitted owner storage");
        Ok(RoutedArrivalOwnerClaim {
            owner: storage.install(ArrivalOwnerClaimKind::Routed(RoutedArrivalOwnerState {
                ingress,
                generation,
                route: self.route.clone(),
                action,
            })),
        })
    }

    /// Close this posted ingress and return every accepted source for
    /// VM-owned shutdown classification.
    ///
    /// The arrival transport receiver calls this after it has closed sender
    /// admission. Returning the entries, rather than destroying them in the
    /// generic channel, preserves the process layer's exact request and
    /// resource retirement terminals.
    #[doc(hidden)]
    pub fn retire_for_shutdown(mut self) -> Vec<StagedEntry> {
        self.retire_posted()
    }
}

impl Drop for ArrivalWakeNotice {
    fn drop(&mut self) {
        drop(self.retire_posted());
    }
}

/// Exact receiver-local root slot carried by its original arrival batch.
///
/// The original weak Inbox brand and slot generation reject foreign owners
/// and reused slots. The locator carries neither a term word nor execution
/// authority; its original queue batch still owns arrival ordering and credit.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SameOwnerInboxArrival {
    inbox: std::sync::Weak<InboxPublicationBrand>,
    slot: usize,
    generation: u64,
}

#[derive(Debug)]
struct SameOwnerInboxArrivalSlot {
    generation: u64,
    payload: Option<ExecutionWord>,
    installed: bool,
}

struct SameOwnerArrivalSlotReservation {
    arrival: SameOwnerInboxArrival,
    append_slot: bool,
}

/// Lexical mutable reborrow of one preadmitted receiver-local root slot.
///
/// Preparation qualifies the original Inbox brand and slot generation before
/// the copy commit. The borrow prevents another Inbox operation from retiring
/// or replacing that slot while the canonical nonmoving writer commits.
#[doc(hidden)]
#[must_use = "a copied arrival target must fill or return to its original preparation"]
pub struct PreparedSameOwnerInboxArrival<'inbox> {
    payload: &'inbox mut ExecutionWord,
    installed: &'inbox mut bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedSameOwnerInboxArrival<'_> {
    /// Consume exactly one opaque committed payload into its original root.
    ///
    /// Arity refusal retains the complete result without allocation or writes.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original unpublished result"
    )]
    pub fn install(
        self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_gc::ProcessBuiltTerm> {
        if built.cohort_len() != Some(1) {
            return Err(built);
        }
        let cohort = built.into_cohort()?;
        let value = cohort
            .into_values()
            .next()
            .expect("one copied payload has one output");
        value.publish_into(self.payload);
        *self.installed = true;
        Ok(())
    }
}

/// One allocation-complete selected signal entry awaiting its exact producer.
///
/// The signal box and queue seal are both owned before a source process claims
/// Directory Closing. Deferred exit-reason replacement may still rewrite the
/// typed recipe in place; publication only moves this prepared entry into the
/// producer queue.
#[doc(hidden)]
pub struct PreparedResidentSignalBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete resident user-message entry awaiting its producer.
#[doc(hidden)]
pub struct PreparedResidentMessageBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// Heap-independent reason retained while one selected port-exit publication
/// reserves its stable destination.
#[derive(Debug)]
#[doc(hidden)]
pub enum PreparedResidentPortExitReason<'reason> {
    /// The fixed `normal` reason needs no resident root.
    Normal,
    /// Every other trappable reason owns one immutable source value.
    Abnormal(&'reason OwnedTerm),
}

/// One allocation-complete system-task reply entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSystemTaskReplyBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete call-trace entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentCallTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete ordinary send-trace entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSendTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete sequential SEND entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSeqTraceSendBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete exit-trace entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentExitTraceBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete sequential-trace receive entry awaiting arrival admission.
#[doc(hidden)]
pub struct PreparedResidentSeqTraceReceiveBatch {
    entry: Option<StagedEntry>,
    batch: PreparedOwnedBatch<StagedEntry>,
}

/// One allocation-complete routes-disabled arrival retained directly by its
/// resident owner.
#[doc(hidden)]
pub struct PreparedOwnerLocalArrivalBatch {
    batch: PreparedOwnedBatch<StagedEntry>,
    messages: usize,
    signals: usize,
    high_priority_signals: usize,
    system_task_requests: usize,
}

/// Exact result of one routes-disabled resident arrival attempt.
#[doc(hidden)]
pub enum OwnerLocalArrivalCommit {
    Accepted,
    Rejected(PreparedOwnerLocalArrivalBatch),
}

impl PreparedOwnerLocalArrivalBatch {
    /// Recover the original single Link signal after an owner-local refusal.
    /// The admitted batch storage and source entry are retained unchanged.
    pub(crate) fn into_single_signal(mut self) -> PreparedResidentSignalBatch {
        assert_eq!(
            (self.messages, self.signals, self.system_task_requests),
            (0, 1, 0)
        );
        let entry = self
            .batch
            .pop_prepared()
            .expect("one prepared Link retains one entry");
        assert!(
            self.batch.is_empty(),
            "one Link has no additional arrival entries"
        );
        PreparedResidentSignalBatch {
            entry: Some(entry),
            batch: self.batch,
        }
    }

    pub(crate) fn into_single_message(mut self) -> PreparedResidentMessageBatch {
        assert_eq!(
            (self.messages, self.signals, self.system_task_requests),
            (1, 0, 0)
        );
        let entry = self
            .batch
            .pop_prepared()
            .expect("one message retains one entry");
        assert!(self.batch.is_empty());
        assert!(matches!(&entry, StagedEntry::ResidentMessage(_)));
        PreparedResidentMessageBatch {
            entry: Some(entry),
            batch: self.batch,
        }
    }

    pub(crate) fn from_batch(
        batch: PreparedOwnedBatch<StagedEntry>,
        messages: usize,
        signals: usize,
        high_priority_signals: usize,
        system_task_requests: usize,
    ) -> Self {
        debug_assert_eq!(messages + signals, 1);
        Self {
            batch,
            messages,
            signals,
            high_priority_signals,
            system_task_requests,
        }
    }

    pub(crate) fn into_entries(self) -> Vec<StagedEntry> {
        self.batch.into_entries()
    }
}

impl PreparedResidentMessageBatch {
    /// Prepare one source-conserving resident user message.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(message: ResidentStagedMessage) -> Result<Self, ResidentStagedMessage> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(message),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentMessage(message)),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

impl PreparedResidentCallTraceBatch {
    /// Complete the clock on the original unpublished trace recipe.
    #[doc(hidden)]
    pub(crate) fn select_timestamp(
        &mut self,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        let Some(StagedEntry::ResidentCallTrace(recipe)) = &mut self.entry else {
            unreachable!("an admitted call trace still owns its original entry");
        };
        recipe.timestamp = timestamp;
    }

    /// Prepare one destination-built call trace without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentCallTraceRecipe,
    ) -> Result<Self, ResidentCallTraceRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(ResidentCallTraceRecipeFailure { recipe }),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentCallTrace(recipe)),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

impl PreparedResidentSendTraceBatch {
    /// Prepare one destination-built ordinary send trace without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentSendTraceRecipe,
    ) -> Result<Self, ResidentSendTraceRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(ResidentSendTraceRecipeFailure { recipe }),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSendTrace(recipe)),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

impl PreparedResidentSeqTraceSendBatch {
    /// Prepare one destination-built sequential SEND without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentSeqTraceSendRecipe,
    ) -> Result<Self, ResidentSeqTraceSendRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(ResidentSeqTraceSendRecipeFailure { recipe }),
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSeqTraceSend(recipe)),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

impl PreparedResidentSeqTraceReceiveBatch {
    /// Prepare one destination-built receive trace without touching its tracer.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub fn try_new(
        recipe: ResidentSeqTraceReceiveRecipe,
    ) -> Result<Self, ResidentSeqTraceReceiveRecipeFailure> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                return Err(ResidentSeqTraceReceiveRecipeFailure { recipe });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSeqTraceReceive(recipe)),
            batch,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

    /// Retain exactly the unrestricted final asynchronous tag for a tuple reply.
    pub(crate) fn try_suspension_tag(
        tag: OwnedTerm,
        status: erly_symbols::Atom,
    ) -> Result<Self, ResidentSystemTaskReplyRecipeFailure> {
        let recipe = ResidentSystemTaskReplyRecipe::SuspensionTag {
            request_id: tag,
            status,
        };
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => {
                return Err(ResidentSystemTaskReplyRecipeFailure {
                    request_id: recipe.into_request_id(),
                });
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(recipe)),
            batch,
        })
    }

    pub(crate) fn select_suspension_status(&mut self, status: erly_symbols::Atom) {
        let Some(StagedEntry::ResidentSystemTaskReply(recipe)) = self.entry.as_mut() else {
            unreachable!("a prepared tag reply retains its canonical source role")
        };
        let ResidentSystemTaskReplyRecipe::SuspensionTag {
            status: current, ..
        } = recipe
        else {
            unreachable!("a suspension reply retains its tag purpose")
        };
        *current = status;
    }

    pub(crate) fn try_process_flag(reference: dreamvm_term::Ref) -> Result<Self, ()> {
        let recipe = ResidentSystemTaskReplyRecipe::ProcessFlag {
            reference,
            previous: None,
            inputs: None,
        };
        let batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
        Ok(Self {
            entry: Some(StagedEntry::ResidentSystemTaskReply(recipe)),
            batch,
        })
    }

    pub(crate) fn retain_process_flag_inputs(
        &mut self,
        source: std::sync::Arc<dreamvm_term::OwnedTermCohort>,
    ) {
        let Some(StagedEntry::ResidentSystemTaskReply(
            ResidentSystemTaskReplyRecipe::ProcessFlag { inputs, .. },
        )) = self.entry.as_mut()
        else {
            unreachable!("flag inputs follow their original reply recipe")
        };
        assert!(inputs.is_none());
        *inputs = Some(source);
    }

    pub(crate) fn take_process_flag_inputs(
        &mut self,
    ) -> Option<std::sync::Arc<dreamvm_term::OwnedTermCohort>> {
        match self.entry.as_mut() {
            Some(StagedEntry::ResidentSystemTaskReply(
                ResidentSystemTaskReplyRecipe::ProcessFlag { inputs, .. },
            )) => inputs.take(),
            _ => None,
        }
    }

    pub(crate) fn select_process_flag_previous(&mut self, previous: usize) {
        let Some(StagedEntry::ResidentSystemTaskReply(
            ResidentSystemTaskReplyRecipe::ProcessFlag {
                previous: current, ..
            },
        )) = self.entry.as_mut()
        else {
            unreachable!("a flag reply retains its scalar purpose")
        };
        *current = Some(previous);
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

impl PreparedResidentSignalBatch {
    pub(crate) fn is_system_task_request(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::ResidentSystemTaskRequest { .. })
        )
    }

    pub(crate) fn is_high_priority(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(StagedEntry::is_high_priority_signal)
    }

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

    /// Prepare one resident signal while recovering its exact owned roots on
    /// capacity refusal.
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_recipe_recover(
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<Self, ResidentSignalPublicationRecipe> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(recipe),
        };
        Ok(Self {
            entry: Some(StagedEntry::Signal(Box::new(
                StagedSignal::from_resident_recipe(recipe),
            ))),
            batch,
        })
    }

    /// Prebuild one port-exit entry while recovering the exact reason on every
    /// fallible reservation rejection.
    pub(crate) fn try_port_exit(
        from: &dreamvm_term::Port,
        reason: PreparedResidentPortExitReason<'_>,
    ) -> Result<Self, ()> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(()),
        };
        let recipe = match reason {
            PreparedResidentPortExitReason::Normal => {
                ResidentSignalPublicationRecipe::normal_port_exit(from.clone())
                    .expect("a normal port exit owns no term roles")
            }
            PreparedResidentPortExitReason::Abnormal(reason) => {
                let mut storage = match OwnedTermCohort::reserve_exact_storage(1) {
                    Ok(storage) => storage,
                    Err(_) => return Err(()),
                };
                storage.push(reason.clone());
                let roots = OwnedTermCohort::from_preallocated(storage)
                    .expect("one exact owned reason always forms one cohort");
                ResidentSignalPublicationRecipe::abnormal_port_exit(from.clone(), roots)
                    .expect("an abnormal port exit owns exactly one term role")
            }
        };
        Ok(Self {
            entry: Some(StagedEntry::Signal(Box::new(
                StagedSignal::from_resident_recipe(recipe),
            ))),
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

    pub(crate) fn retain_process_flag_inputs(
        &mut self,
        source: std::sync::Arc<dreamvm_term::OwnedTermCohort>,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("flag inputs retain their original signal")
        };
        let StagedSignalKind::ProcessFlagRequest { reply, .. } = &mut signal.0 else {
            unreachable!("flag inputs retain their original request")
        };
        reply.retain_process_flag_inputs(source);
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

    /// Prepare one identity signal while returning its exact source on a
    /// carrier-allocation refusal.
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_identity_recover(
        signal: Signal,
    ) -> Result<Self, (std::collections::TryReserveError, Signal)> {
        let batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(error) => return Err((error, signal)),
        };
        Ok(Self {
            entry: Some(StagedEntry::Signal(Box::new(
                StagedSignal::from_identity_signal(signal),
            ))),
            batch,
        })
    }

    pub(crate) fn select_process_suspension_result(
        &mut self,
        result: dreamvm_resources::ProcessSuspensionResult,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a suspension reply retains one identity signal")
        };
        let StagedSignalKind::ProcessSuspensionReply { fence, .. } = &mut signal.0 else {
            unreachable!("a suspension reply retains its exact fence")
        };
        fence.select(result);
    }

    /// Mark the unique stable liveness reply as a live-target answer.
    pub(crate) fn select_native_info_snapshot(
        &mut self,
        value: Option<crate::NativeResidentSnapshot>,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a native diagnostic reply retains its identity signal")
        };
        let StagedSignalKind::NativeInfoReply { fence } = &mut signal.0 else {
            unreachable!("a native diagnostic reply retains its exact purpose")
        };
        fence.select(value);
    }

    pub(crate) fn mark_process_liveness_alive(&mut self) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("a prepared liveness reply retains one identity signal")
        };
        let StagedSignalKind::ProcessLivenessReply { fence } = &mut signal.0 else {
            unreachable!("a prepared liveness reply retains its exact fence")
        };
        fence.mark_alive();
    }

    /// Select a source-free trace snapshot in the exact prepared reply fence.
    pub(crate) fn select_trace_info_result(
        &mut self,
        snapshot: Result<
            dreamvm_resources::ResidentTraceInfoSnapshot,
            dreamvm_resources::ResidentTraceInfoFailure,
        >,
    ) {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            unreachable!("an introspection reply retains one identity signal")
        };
        let StagedSignalKind::IntrospectReply { fence } = &mut signal.0 else {
            unreachable!("an introspection reply retains its exact fence")
        };
        fence.select_trace_info(snapshot);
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

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unpublished recipe or batch with its source owner and reserved storage intact"
    )]
    pub(crate) fn try_into_batch(mut self) -> Result<PreparedOwnedBatch<StagedEntry>, Self> {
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

/// One producer admission held after its paired notice is allocation-complete.
///
/// The signal remains private until the caller publishes it and consumes the
/// returned wake claim into the already-prepared notice. Dropping an
/// uncommitted admission releases the producer lock before destroying the
/// detached signal batch.
pub(crate) struct PreparedResidentSignalCommit<'producer> {
    producer: &'producer Arc<ArrivalIngress>,
    staged: Option<std::sync::MutexGuard<'producer, ArrivalIngressState>>,
    batch: Option<PreparedOwnedBatch<StagedEntry>>,
    system_task_request: bool,
    high_priority: bool,
}

impl PreparedResidentSignalCommit<'_> {
    /// Restore the original allocation-complete signal after a revoked loan.
    /// The arrival lock is released before returning its unchanged source.
    pub(crate) fn into_uncommitted_signal(mut self) -> PreparedResidentSignalBatch {
        drop(self.staged.take());
        let mut batch = self
            .batch
            .take()
            .expect("an uncommitted signal retains its batch");
        let entry = batch
            .pop_prepared()
            .expect("one signal occupies one reserved entry");
        assert!(
            batch.is_empty(),
            "one signal has no additional source entries"
        );
        PreparedResidentSignalBatch {
            entry: Some(entry),
            batch,
        }
    }

    /// Publish the signal before consuming its wake claim into the notice.
    pub(crate) fn commit(mut self) -> Option<ArrivalWakeClaim> {
        let batch = self.batch.take()?;
        let Some(staged) = self.staged.as_mut() else {
            drop(batch);
            return None;
        };
        let was_quiet = staged.accepted == staged.observed
            && staged.batch.is_none()
            && matches!(staged.wake, ArrivalWakeState::Quiet(_));
        let accepted = staged
            .accepted
            .checked_add(1)
            .expect("arrival accepted frontier exhausted");
        let signals = staged
            .signals
            .checked_add(1)
            .expect("signal count overflowed");
        let high_priority_signals = staged
            .high_priority_signals
            .checked_add(usize::from(self.high_priority))
            .expect("high-priority signal count overflowed");
        let system_task_requests = if self.system_task_request {
            staged
                .system_task_requests
                .checked_add(1)
                .expect("system-task request count overflowed")
        } else {
            staged.system_task_requests
        };
        let wake_generation = was_quiet.then(|| {
            staged
                .wake
                .generation()
                .checked_add(1)
                .expect("arrival wake generation exhausted")
        });
        staged.commit_prepared(batch);
        staged.accepted = accepted;
        staged.signals = signals;
        staged.high_priority_signals = high_priority_signals;
        staged.system_task_requests = system_task_requests;
        let claim = self.producer.publish_wake_claim(staged, wake_generation);
        staged.assert_invariants();
        claim
    }
}

impl Drop for PreparedResidentSignalCommit<'_> {
    fn drop(&mut self) {
        drop(self.staged.take());
        drop(self.batch.take());
    }
}

/// One producer admission held after its paired reply notice is prepared.
pub(crate) struct PreparedResidentSystemTaskReplyCommit<'producer> {
    producer: &'producer Arc<ArrivalIngress>,
    staged: Option<std::sync::MutexGuard<'producer, ArrivalIngressState>>,
    batch: Option<PreparedOwnedBatch<StagedEntry>>,
}

impl PreparedResidentSystemTaskReplyCommit<'_> {
    /// Recover the original user message before arrival publication.
    /// The ingress guard is released before its source is returned.
    pub(crate) fn into_uncommitted_message(mut self) -> PreparedResidentMessageBatch {
        drop(self.staged.take());
        let mut batch = self
            .batch
            .take()
            .expect("an uncommitted message retains its batch");
        let entry = batch
            .pop_prepared()
            .expect("one message retains one reserved entry");
        assert!(batch.is_empty(), "one message has no additional entries");
        assert!(matches!(&entry, StagedEntry::ResidentMessage(_)));
        PreparedResidentMessageBatch {
            entry: Some(entry),
            batch,
        }
    }

    pub(crate) fn commit(mut self) -> Option<ArrivalWakeClaim> {
        let batch = self.batch.take()?;
        let Some(staged) = self.staged.as_mut() else {
            drop(batch);
            return None;
        };
        let was_quiet = staged.accepted == staged.observed
            && staged.batch.is_none()
            && matches!(staged.wake, ArrivalWakeState::Quiet(_));
        let accepted = staged
            .accepted
            .checked_add(1)
            .expect("arrival accepted frontier exhausted");
        let messages = staged
            .messages
            .checked_add(1)
            .expect("message count overflowed");
        let wake_generation = was_quiet.then(|| {
            staged
                .wake
                .generation()
                .checked_add(1)
                .expect("arrival wake generation exhausted")
        });
        staged.commit_prepared(batch);
        staged.accepted = accepted;
        staged.messages = messages;
        let claim = self.producer.publish_wake_claim(staged, wake_generation);
        staged.assert_invariants();
        claim
    }
}

impl Drop for PreparedResidentSystemTaskReplyCommit<'_> {
    fn drop(&mut self) {
        drop(self.staged.take());
        drop(self.batch.take());
    }
}

impl StagedSignal {
    fn is_resident_recipe(&self) -> bool {
        matches!(self.0, StagedSignalKind::Resident(_))
    }

    fn is_high_priority(&self) -> bool {
        matches!(
            &self.0,
            StagedSignalKind::Resident(recipe) if recipe.is_high_priority()
        )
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
#[doc(hidden)]
pub struct GuardedResidentStagedDrain {
    owner: Option<ArrivalOwnerClaim>,
}

/// One unwind-safe staged front claim.
#[doc(hidden)]
pub struct GuardedResidentStagedFront<'drain> {
    drain: &'drain mut GuardedResidentStagedDrain,
    entry: Option<StagedEntry>,
    is_message: bool,
    is_high_priority: bool,
    is_system_task_request: bool,
}

/// Prepared rootless publication which restores its claimed source on unwind.
#[doc(hidden)]
pub struct GuardedResidentRootlessStagedPublication<'drain> {
    front: Option<GuardedResidentStagedFront<'drain>>,
    publication: Option<PrevalidatedResidentSignalPublication>,
    #[cfg(test)]
    reject_postcommit: bool,
}

/// Result of reserving one guarded rootless producer front.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the guarded source and its prepared destination stay together for allocation-free restoration"
)]
pub enum ResidentRootlessStagedFrontPreparation<'drain> {
    /// The source and destination reservation remain joined until publication.
    Prepared(GuardedResidentRootlessStagedPublication<'drain>),
    /// A rooted source remains armed at the exact FIFO front.
    Rooted(GuardedResidentStagedFront<'drain>),
    /// A permanent reservation or validation failure retains the exact front.
    Fatal(GuardedResidentStagedFront<'drain>),
}

/// Armed rooted publication which restores its exact producer front on drop.
#[doc(hidden)]
pub struct GuardedResidentStagedPublication<'drain> {
    front: Option<GuardedResidentStagedFront<'drain>>,
    publication: Option<PrevalidatedResidentStagedPublication>,
}

/// Result of prevalidating one rooted arrival front.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub enum ResidentStagedFrontPreparation<'drain> {
    Prepared(GuardedResidentStagedPublication<'drain>),
    /// Persistent origin withdrawn before any destination graph is installed.
    Discard(GuardedResidentStagedFront<'drain>),
    Retry(GuardedResidentStagedFront<'drain>),
    Fatal(GuardedResidentStagedFront<'drain>),
}

impl GuardedResidentStagedFront<'_> {
    /// Reference carried by an untagged resident DOWN at this exact front.
    /// Exact persistent origin carried by this original ingress front.
    #[doc(hidden)]
    pub fn time_offset_reference(&self) -> Option<&Ref> {
        let StagedEntry::Signal(signal) = self.entry.as_ref()? else {
            return None;
        };
        let StagedSignalKind::Resident(recipe) = &signal.0 else {
            return None;
        };
        recipe.time_offset_reference()
    }

    pub(crate) fn untagged_down_ref(&self) -> Option<&Ref> {
        let StagedEntry::Signal(signal) = self.entry.as_ref()? else {
            return None;
        };
        let StagedSignalKind::Resident(recipe) = &signal.0 else {
            return None;
        };
        recipe.untagged_down_ref()
    }

    /// Enrich this same front before destination prevalidation. The caller
    /// keeps its original immutable tag owner until signal fold commits.
    pub(crate) fn try_attach_down_tag(&mut self, tag: OwnedTerm) -> Result<(), ()> {
        let Some(StagedEntry::Signal(signal)) = self.entry.as_mut() else {
            return Err(());
        };
        let StagedSignalKind::Resident(recipe) = &mut signal.0 else {
            return Err(());
        };
        recipe.try_attach_down_tag(tag)
    }

    fn restore_current(&mut self) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        let owner = self
            .drain
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        owner.with_state(|state| {
            let drain = state
                .batch
                .as_mut()
                .expect("an active arrival front retains its source batch");
            if let Err(entry) = drain.restore_front(entry) {
                std::mem::forget(entry);
            }
            state.borrowed = state
                .borrowed
                .checked_sub(1)
                .expect("one borrowed arrival front remains accounted");
            state.assert_invariants();
        });
        owner.notify_quiesced();
    }

    /// Restore this exact FIFO front and return its resident owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the active front loses its source batch or owner claim, or
    /// restoring it violates arrival accounting.
    #[must_use]
    pub fn restore_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        self.restore_current();
        self.drain
            .owner
            .take()
            .expect("an unfinished arrival drain retains its owner claim")
    }

    fn is_rootless_identity(&self) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::Signal(signal)) if !signal.is_resident_recipe()
        )
    }

    /// Whether this FIFO front names the exact receiver-local copied row.
    /// The weak Inbox brand and slot generation remain observations only.
    #[must_use]
    #[doc(hidden)]
    pub fn is_same_owner_arrival(&self, expected: &SameOwnerInboxArrival) -> bool {
        matches!(
            self.entry.as_ref(),
            Some(StagedEntry::ResidentMessage(ResidentStagedMessage {
                source: ResidentStagedMessageSource::SameOwner(actual), ..
            })) if actual.inbox.ptr_eq(&expected.inbox)
                && actual.slot == expected.slot
                && actual.generation == expected.generation
        )
    }

    /// Whether this exact arrival front installs an ordered process signal.
    /// The receiver services that prefix before importing later messages.
    #[must_use]
    #[doc(hidden)]
    pub fn is_signal(&self) -> bool {
        matches!(self.entry.as_ref(), Some(StagedEntry::Signal(_)))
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
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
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
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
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

    /// Retire one exact introspection request and return its owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the active front loses its entry or owner claim, or committing
    /// the front violates arrival accounting.
    ///
    /// # Errors
    ///
    /// Returns the unchanged guarded front if its entry is not the requested
    /// request kind. Dropping that front restores the entry for retry.
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_introspect_request_and_take_owner(
        mut self,
    ) -> Result<(RetiredSelectedIntrospectRequest, ArrivalOwnerClaim), Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry.retire_selected_introspect_request() {
            Ok(retired) => {
                let owner = self.commit_and_take_owner_claim();
                Ok((retired, owner))
            }
            Err(entry) => {
                self.entry = Some(entry);
                Err(self)
            }
        }
    }

    /// Retire one exact system-task request and return its owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the active front loses its entry or owner claim, or committing
    /// the front violates arrival accounting.
    ///
    /// # Errors
    ///
    /// Returns the unchanged guarded front if its entry is not the requested
    /// request kind. Dropping that front restores the entry for retry.
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_system_task_request_and_take_owner(
        mut self,
    ) -> Result<(RetiredSelectedSystemTaskRequest, ArrivalOwnerClaim), Self> {
        let entry = self
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match entry {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                let owner = self.commit_and_take_owner_claim();
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok((
                    RetiredSelectedSystemTaskRequest {
                        failure,
                        source_drop,
                    },
                    owner,
                ))
            }
            entry => {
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
    fn commit_state(&mut self) {
        assert!(
            self.entry.is_none(),
            "a staged front cannot commit before source transit"
        );
        let owner = self
            .drain
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        owner.with_state(|state| {
            state.observed = state
                .observed
                .checked_add(1)
                .expect("arrival observed frontier exhausted");
            state.borrowed = state
                .borrowed
                .checked_sub(1)
                .expect("one committed arrival front remains accounted");
            if self.is_message {
                state.messages = state
                    .messages
                    .checked_sub(1)
                    .expect("one committed message was counted in the arrival cohort");
            } else {
                state.signals = state
                    .signals
                    .checked_sub(1)
                    .expect("one committed signal was counted in the arrival cohort");
                if self.is_system_task_request {
                    state.system_task_requests = state.system_task_requests.checked_sub(1).expect(
                        "one committed system-task request was counted in the arrival cohort",
                    );
                }
                if self.is_high_priority {
                    state.high_priority_signals =
                        state.high_priority_signals.checked_sub(1).expect(
                            "one committed high-priority signal was counted in the arrival cohort",
                        );
                }
            }
            state.assert_invariants();
        });
        owner.notify_quiesced();
    }

    fn commit(mut self) {
        self.commit_state();
    }

    /// Commit this exact front and return the claim for a later owner slot.
    ///
    /// # Panics
    ///
    /// Panics if the source has not entered transit, the owner claim is absent,
    /// or the observed frontier and borrowed-front counters cannot advance.
    #[must_use]
    pub fn commit_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        self.commit_state();
        self.drain
            .owner
            .take()
            .expect("an unfinished arrival drain retains its owner claim")
    }

    /// Complete only this withdrawn notification and return its original source
    /// for retirement after the resident loan. The suffix keeps its owner claim.
    ///
    /// # Panics
    ///
    /// Panics if the original source or arrival owner claim is absent.
    #[must_use]
    pub fn discard_and_take_owner_claim(mut self) -> (StagedEntry, ArrivalOwnerClaim) {
        let entry = self
            .entry
            .take()
            .expect("discard retains its exact source front");
        self.commit_state();
        let owner = self
            .drain
            .owner
            .take()
            .expect("discard keeps the original suffix claim");
        (entry, owner)
    }

    /// Seal admission and retire the current source plus untouched suffix.
    ///
    /// # Panics
    ///
    /// Panics if the guarded current source or its owner claim is absent.
    pub fn seal_admission_and_retire(mut self) -> Vec<StagedEntry> {
        let current = self
            .entry
            .take()
            .expect("fatal containment retains its current source");
        self.drain
            .seal_admission_and_retire_current_and_suffix(current)
    }

    /// Seal admission after the installer has irreversibly retired the source.
    ///
    /// # Panics
    ///
    /// Panics if the source has not moved out of the front or its owner claim
    /// is absent.
    pub fn seal_admission_after_source_transit(self) -> Vec<StagedEntry> {
        assert!(
            self.entry.is_none(),
            "source transit begins only after the guarded source moves"
        );
        self.drain.seal_admission_and_retire_suffix()
    }
}

impl GuardedResidentRootlessStagedPublication<'_> {
    /// Publish the prevalidated identity signal and retire its exact source.
    ///
    /// A rejected postcommit conversion returns the still-armed transaction.
    /// Dropping that transaction restores the source at the producer front.
    ///
    /// # Errors
    ///
    /// Returns the still-armed transaction if its identity publication cannot
    /// become a rootless postcommit carrier. Drop restores the original front.
    ///
    /// # Panics
    ///
    /// Panics if the armed transaction loses its publication or source claim,
    /// or the prevalidated destination and arrival accounting disagree.
    #[allow(
        clippy::result_large_err,
        reason = "failed conversion returns the armed publication for exact producer-front restoration"
    )]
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
    ///
    /// # Panics
    ///
    /// Panics if the transaction loses its publication or source claim, or
    /// restoring that source would replace an already retained entry.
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
}

impl GuardedResidentStagedPublication<'_> {
    /// Install an already copied receiver-local message without moving roots.
    ///
    /// A miss keeps this exact prepared front armed for the ordinary consumer.
    /// Qualification reads the current payload under the original heap loan;
    /// no inventory, import, collection or callback can run on this branch.
    ///
    /// # Errors
    ///
    /// Returns a miss without consuming the prepared publication if its source
    /// is not the exact copied-message family, its token is not reset, or its
    /// current payload fails qualification under this heap loan.
    ///
    /// # Panics
    ///
    /// Panics if a qualified copied-message publication changes family or the
    /// canonical nonmoving installer violates its no-further-refusal contract.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "a miss leaves the original prepared front armed for its canonical consumer"
    )]
    pub fn try_install_same_owner_message(
        &mut self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<SchedulerResidentInboxPostcommitPublication, ()> {
        let Some(PrevalidatedResidentStagedPublication::Message(message)) =
            self.publication.as_ref()
        else {
            return Err(());
        };
        if !matches!(message.source, ResidentStagedMessageSource::SameOwner(_))
            || !matches!(message.token, ResidentInboxMsgToken::Nil)
            || heap.with_term_ref(message.payload, |_| ()).is_err()
        {
            return Err(());
        }
        let PrevalidatedResidentStagedPublication::Message(message) = self.take_publication()
        else {
            unreachable!("the qualified publication remains the original message");
        };
        // The canonical SameOwner installer neither imports nor moves roots.
        // Refusing admission here cannot manufacture a root inventory.
        Ok(message
            .install_for_scheduler_terminal(heap, lease, atoms, |_| Err::<Rootset<'_>, ()>(()))
            .unwrap_or_else(|_| {
                panic!("a qualified copied message installs without further refusal")
            }))
    }

    /// Lend the prevalidated carrier to the one destination installer.
    ///
    /// # Panics
    ///
    /// Panics if this transaction no longer owns an unconsumed publication.
    pub fn take_publication(&mut self) -> PrevalidatedResidentStagedPublication {
        self.publication
            .take()
            .expect("an armed rooted transaction retains one publication")
    }

    /// Restore a retryable installer result to the still-guarded FIFO front.
    ///
    /// # Panics
    ///
    /// Panics if the source claim is absent or already holds a restored entry.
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
    ///
    /// # Panics
    ///
    /// Panics if the publication has not been consumed, its source claim is
    /// absent, or committing the front violates arrival accounting.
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

    /// Commit one installed front and return the owner claim for a later slot.
    ///
    /// # Panics
    ///
    /// Panics if installation has not consumed the publication or the source
    /// and owner claims no longer satisfy the front-commit contract.
    #[must_use]
    pub fn commit_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        assert!(
            self.publication.is_none(),
            "rooted publication commits only after installation"
        );
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .commit_and_take_owner_claim()
    }

    /// Restore an uncommitted front and return the owner claim for retry.
    ///
    /// # Panics
    ///
    /// Panics if the source claim is absent or restoring the publication
    /// would replace an already retained entry.
    #[must_use]
    pub fn restore_and_take_owner_claim(mut self) -> ArrivalOwnerClaim {
        if let Some(publication) = self.publication.take() {
            let entry = publication.into_staged_entry();
            let front = self
                .front
                .as_mut()
                .expect("an armed rooted transaction retains its source claim");
            assert!(front.entry.replace(entry).is_none());
        }
        self.front
            .take()
            .expect("an armed rooted transaction retains its source claim")
            .restore_and_take_owner_claim()
    }

    /// Seal admission after one-way source transit rejected.
    ///
    /// # Panics
    ///
    /// Panics if the installer has not consumed the publication or its source
    /// claim and owner claim are absent.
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

impl Drop for GuardedResidentStagedPublication<'_> {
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

impl Drop for GuardedResidentRootlessStagedPublication<'_> {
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

impl Drop for GuardedResidentStagedFront<'_> {
    fn drop(&mut self) {
        self.restore_current();
    }
}

impl GuardedResidentStagedDrain {
    /// Seal ingress admission while retaining every previously admitted
    /// source in this guarded FIFO.
    ///
    /// Owner-exit preparation uses this before installing the prefix under its
    /// complete holder inventory. A later producer therefore observes closure,
    /// while unwind still restores every unconsumed source through this
    /// guard's ordinary drop path.
    ///
    /// # Panics
    ///
    /// Panics if this active drain has lost its owner claim.
    pub fn seal_admission(&mut self) {
        let owner = self
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        owner.seal_admission();
    }

    /// Claim the next exact FIFO entry while retaining unwind restoration.
    ///
    /// # Panics
    ///
    /// Panics if the owner claim or its wake generation no longer matches the
    /// active drain, or arrival borrowed-front accounting overflows.
    pub fn claim_front<'drain>(&'drain mut self) -> Option<GuardedResidentStagedFront<'drain>> {
        let owner = self
            .owner
            .as_mut()
            .expect("an active arrival drain retains its owner claim");
        let generation = owner.generation();
        let claimed = owner.with_state(|state| {
            assert!(
                !state.owner_transfer,
                "an arrival owner drains only after completed handoff"
            );
            assert!(matches!(
                state.wake,
                ArrivalWakeState::OwnerClaimed(current) if current == generation
            ));
            loop {
                let entry = state.batch.as_mut().and_then(Iterator::next);
                if let Some(entry) = entry {
                    state.borrowed = state
                        .borrowed
                        .checked_add(1)
                        .expect("arrival borrowed-front count overflowed");
                    let is_message = matches!(
                        entry,
                        StagedEntry::ResidentMessage(_)
                            | StagedEntry::ResidentSystemTaskReply(_)
                            | StagedEntry::ResidentCallTrace(_)
                            | StagedEntry::ResidentSendTrace(_)
                            | StagedEntry::ResidentSeqTraceSend(_)
                            | StagedEntry::ResidentExitTrace(_)
                            | StagedEntry::ResidentSeqTraceReceive(_)
                    );
                    let is_system_task_request =
                        matches!(entry, StagedEntry::ResidentSystemTaskRequest { .. });
                    let is_high_priority = entry.is_high_priority_signal();
                    break Some((entry, is_message, is_high_priority, is_system_task_request));
                }
                state.batch = None;
                if state.queue.is_empty() {
                    state.wake = if state.closed {
                        ArrivalWakeState::Terminal(generation)
                    } else {
                        ArrivalWakeState::Quiet(generation)
                    };
                    state.assert_invariants();
                    break None;
                }
                state.batch = Some(state.queue.drain());
            }
        });
        let Some((entry, is_message, is_high_priority, is_system_task_request)) = claimed else {
            owner.notify_quiesced();
            self.owner.take();
            return None;
        };
        Some(GuardedResidentStagedFront {
            drain: self,
            entry: Some(entry),
            is_message,
            is_high_priority,
            is_system_task_request,
        })
    }

    /// Seal producer admission and move the current source and suffix out.
    fn seal_admission_and_retire_current_and_suffix(
        &mut self,
        current: StagedEntry,
    ) -> Vec<StagedEntry> {
        let mut owner = self
            .owner
            .take()
            .expect("an active arrival drain retains its owner claim");
        let generation = owner.generation();
        let retired = owner.with_state(|state| {
            state.closed = true;
            state.wake = ArrivalWakeState::Terminal(generation);
            let suffix_len =
                state.batch.as_ref().map_or(0, OwnedBatchDrain::len) + state.queue.len();
            let mut retired = Vec::with_capacity(suffix_len.saturating_add(1));
            retired.push(current);
            if let Some(drain) = state.batch.take() {
                retired.extend(drain);
            }
            retired.extend(state.queue.drain());
            state.observed = state.accepted;
            state.borrowed = 0;
            state.messages = 0;
            state.signals = 0;
            state.high_priority_signals = 0;
            state.system_task_requests = 0;
            state.assert_invariants();
            retired
        });
        owner.notify_quiesced();
        retired
    }

    fn seal_admission_and_retire_suffix(&mut self) -> Vec<StagedEntry> {
        let mut owner = self
            .owner
            .take()
            .expect("an active arrival drain retains its owner claim");
        let generation = owner.generation();
        let retired = owner.with_state(|state| {
            state.closed = true;
            state.wake = ArrivalWakeState::Terminal(generation);
            let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
            retired.extend(state.queue.drain());
            state.observed = state.accepted;
            state.borrowed = 0;
            state.messages = 0;
            state.signals = 0;
            state.high_priority_signals = 0;
            state.system_task_requests = 0;
            state.assert_invariants();
            retired
        });
        owner.notify_quiesced();
        retired
    }

    /// Return the exact owner claim when destination work must retry.
    ///
    /// # Panics
    ///
    /// Panics if the unfinished drain no longer retains its owner claim.
    #[must_use]
    pub fn into_owner_claim(mut self) -> ArrivalOwnerClaim {
        self.owner
            .take()
            .expect("an unfinished arrival drain retains its owner claim")
    }

    /// Seal the ingress and return its unclaimed accepted suffix for the
    /// process-exit retirement transaction.
    #[doc(hidden)]
    pub fn seal_and_take_staged(mut self) -> Vec<StagedEntry> {
        self.seal_admission_and_retire_suffix()
    }
}

impl Drop for GuardedResidentStagedDrain {
    fn drop(&mut self) {
        let Some(mut owner) = self.owner.take() else {
            return;
        };
        let generation = owner.generation();
        let retired = owner.with_state(|state| {
            if !matches!(
                state.wake,
                ArrivalWakeState::OwnerClaimed(current) if current == generation
            ) {
                return None;
            }
            state.closed = true;
            let mut retired = state.batch.take().map_or_else(Vec::new, Iterator::collect);
            retired.extend(state.queue.drain());
            state.observed = state.accepted;
            state.borrowed = 0;
            state.messages = 0;
            state.signals = 0;
            state.high_priority_signals = 0;
            state.system_task_requests = 0;
            state.wake = ArrivalWakeState::Terminal(generation);
            state.assert_invariants();
            Some(retired)
        });
        let Some(retired) = retired else {
            return;
        };
        owner.notify_quiesced();
        drop(retired);
    }
}

impl ArrivalIngress {
    /// Fence owner consumption before an exact resident handoff.
    ///
    /// The caller holds the withdrawn resident. An existing owner claim must
    /// be supplied as proof; the caller retains it with the complete body.
    /// No accepted source, wake generation, or frontier changes on refusal.
    ///
    /// # Errors
    /// Returns refusal for closed, already fenced, borrowed, or mismatched ownership.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the integrator retains the entire source on refusal"
    )]
    pub fn prepare_owner_transfer(
        self: &Arc<Self>,
        owner: Option<&ArrivalOwnerClaim>,
    ) -> Result<ArrivalOwnerTransferFence, ()> {
        let mut state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed || state.owner_transfer || state.borrowed != 0 {
            return Err(());
        }
        match (state.wake, owner) {
            (ArrivalWakeState::OwnerClaimed(generation), Some(owner)) => {
                let Some(ArrivalOwnerClaimKind::Routed(held)) = owner.storage.0[0].as_ref() else {
                    return Err(());
                };
                if held.generation != generation || !Arc::ptr_eq(&held.ingress, self) {
                    return Err(());
                }
            }
            (ArrivalWakeState::OwnerClaimed(_) | ArrivalWakeState::Terminal(_), _)
            | (_, Some(_)) => return Err(()),
            _ => {}
        }
        state.owner_transfer = true;
        Ok(ArrivalOwnerTransferFence {
            ingress: Arc::clone(self),
            armed: true,
        })
    }

    fn publish_wake_claim(
        self: &Arc<Self>,
        state: &mut ArrivalIngressState,
        generation: Option<u64>,
    ) -> Option<ArrivalWakeClaim> {
        let generation = generation?;
        state.wake = ArrivalWakeState::Claimed(generation);
        Some(ArrivalWakeClaim {
            ingress: Arc::clone(self),
            generation,
        })
    }

    /// Whether one admitted arrival entry awaits owner consumption.
    #[doc(hidden)]
    pub fn has_staged(&self) -> bool {
        let state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.accepted != state.observed
    }

    /// Whether a staged direct kill must dominate an ordinary owner service.
    ///
    /// This scalar observation neither claims nor projects an entry. The
    /// owning scheduler uses it only to decide whether the guarded stable
    /// drain must run before a same-IP semantic Service barrier.
    #[doc(hidden)]
    pub fn has_staged_high_priority_signal(&self) -> bool {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .high_priority_signals
            != 0
    }

    /// Whether one public system-task request awaits the owner-side FIFO fold.
    ///
    /// The scalar does not grant priority or project the request. It only lets
    /// the owner run the ordinary guarded drain before resuming a same-IP
    /// semantic service, matching OTP's signal-order-preserving system-task
    /// scheduling boundary.
    #[doc(hidden)]
    pub fn has_staged_resident_system_task_request(&self) -> bool {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .system_task_requests
            != 0
    }

    /// Compile-time ownership contract for the cross-scheduler staging owner.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self { staged, quiesced } = self;

        let _: &Mutex<ArrivalIngressState> = staged;

        let _: &Condvar = quiesced;

        let _: fn(&StagedEntry) = StagedEntry::assert_detached_root_contract;
    }

    /// A fresh, empty producer handle.
    pub(crate) fn new(closed: bool) -> Arc<Self> {
        Arc::new(Self {
            staged: Mutex::new(ArrivalIngressState::new(closed)),

            quiesced: Condvar::new(),
        })
    }

    /// Commit one allocation-complete selected signal entry.
    ///
    /// Rejection returns ownership out of the staging lock before destruction.
    /// The caller may therefore pair this with a prepared wake without a lock
    /// re-entry or payload destructor running in the producer critical section.
    #[allow(
        clippy::result_large_err,
        reason = "closed admission returns the unchanged allocation-complete signal batch"
    )]
    pub(crate) fn begin_prepared_resident_signal_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentSignalBatch,
    ) -> Result<PreparedResidentSignalCommit<'_>, PreparedResidentSignalBatch> {
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            drop(guard);
            return Err(prepared);
        }
        let system_task_request = prepared.is_system_task_request();
        let high_priority = prepared
            .entry
            .as_ref()
            .is_some_and(StagedEntry::is_high_priority_signal);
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
            system_task_request,
            high_priority,
        })
    }

    /// Admit one allocation-complete system-task reply with its paired wake.
    pub(crate) fn begin_prepared_system_task_reply_commit(
        self: &Arc<Self>,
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
        if guard.closed {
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

    /// Admit one allocation-complete resident user message with its wake.
    pub(crate) fn begin_prepared_resident_message_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentMessageBatch,
    ) -> Option<PreparedResidentSystemTaskReplyCommit<'_>> {
        self.begin_prepared_resident_message_commit_recover(prepared)
            .ok()
    }

    /// Refusal retains the exact source and its reserved batch storage.
    #[allow(
        clippy::result_large_err,
        reason = "refusal conserves the original unpublished message"
    )]
    pub(crate) fn begin_prepared_resident_message_commit_recover(
        self: &Arc<Self>,
        prepared: PreparedResidentMessageBatch,
    ) -> Result<PreparedResidentSystemTaskReplyCommit<'_>, PreparedResidentMessageBatch> {
        let batch = prepared.try_into_batch()?;
        let guard = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let commit = PreparedResidentSystemTaskReplyCommit {
            producer: self,
            staged: Some(guard),
            batch: Some(batch),
        };
        if commit
            .staged
            .as_ref()
            .expect("the original ingress guard is held")
            .closed
        {
            return Err(commit.into_uncommitted_message());
        }
        let staged = commit
            .staged
            .as_ref()
            .expect("the original ingress guard is held");
        staged
            .accepted
            .checked_add(1)
            .expect("arrival accepted frontier exhausted");
        staged
            .messages
            .checked_add(1)
            .expect("message count overflowed");
        if staged.accepted == staged.observed
            && staged.batch.is_none()
            && matches!(staged.wake, ArrivalWakeState::Quiet(_))
        {
            staged
                .wake
                .generation()
                .checked_add(1)
                .expect("arrival wake generation exhausted");
        }
        Ok(commit)
    }

    /// Admit one allocation-complete call trace with its paired wake.
    pub(crate) fn begin_prepared_call_trace_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentCallTraceBatch,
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
        if guard.closed {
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

    /// Admit one allocation-complete ordinary send trace with its paired wake.
    pub(crate) fn begin_prepared_send_trace_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentSendTraceBatch,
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
        if guard.closed {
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

    /// Admit one allocation-complete sequential SEND with its paired wake.
    pub(crate) fn begin_prepared_seq_trace_send_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentSeqTraceSendBatch,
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
        if guard.closed {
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
    pub(crate) fn begin_prepared_exit_trace_commit(
        self: &Arc<Self>,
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
        if guard.closed {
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

    /// Admit one allocation-complete receive trace with its paired wake.
    pub(crate) fn begin_prepared_seq_trace_receive_commit(
        self: &Arc<Self>,
        prepared: PreparedResidentSeqTraceReceiveBatch,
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
        if guard.closed {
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

    /// Fence and take one selected owner-side staged batch.
    ///
    /// The returned guard retains the producer mutex through destination
    /// publication. This is intentionally narrower than a generic dequeue:
    /// only the scheduler owner may combine it with a complete resident root
    /// transaction.
    #[doc(hidden)]
    pub fn begin_guarded_resident_drain(
        owner: impl Into<ArrivalOwnerClaim>,
    ) -> GuardedResidentStagedDrain {
        GuardedResidentStagedDrain {
            owner: Some(owner.into()),
        }
    }

    pub(crate) fn close_admission(&self) {
        let mut state = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        if matches!(state.wake, ArrivalWakeState::Quiet(_)) {
            state.wake = ArrivalWakeState::Terminal(state.wake.generation());
        }
        state.assert_invariants();
    }
}

// ---------------------------------------------------------------------------
// Inbox
// ---------------------------------------------------------------------------

/// The per-process inbound queue: arrival-ordered messages and signals, plus
/// the separate EEP-76 priority-message lane.
///
/// The message-facing API (`push_message`, `try_receive`, `peek_current`,
/// `advance_save`, `consume_current`, `reset_save`, `peek_all`, `sweep`, ...)
/// presents the same selective-receive semantics the prior `Mailbox` did, but
/// over the MESSAGE entries of the unified deque -- signal entries are skipped
/// by the scan. The signal-facing API (`push_signal`, `next_signal`,
/// `pending_fatal_exit`, ...) presents the prior `SignalQueue` behaviour.
pub struct Inbox {
    seq_trace_generation: Option<crate::SeqTraceResetGeneration>,
    /// Safe owner identity and exclusive nonwrapping publication epoch.
    publication_identity: InboxPublicationIdentity,
    /// Messages and signals in true arrival order.
    entries: VecDeque<InboxEntry>,
    /// Pending copied roots remain invisible until their original FIFO front.
    same_owner_arrivals: Vec<SameOwnerInboxArrivalSlot>,
    /// Selected EEP-76 priority-message lane. It is scanned before `entries`
    /// and preserves FIFO within the priority class without positional deque
    /// insertion after the heap commit.
    priority_messages: VecDeque<InboxEntry>,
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

    /// Selected scan cursor for the independent priority-message lane.
    priority_save_ptr: usize,
    /// Packed count of [`InboxEntry::Message`] entries and the exact number of
    /// in-place term slots [`Self::visit_roots_mut`] will expose from on-heap
    /// messages and their live sequence-trace labels.
    ///
    /// Packing both values into the former message-count word keeps the hot
    /// process layout unchanged. The collector uses the O(1) root half to
    /// reserve a large default on-heap mailbox in one allocation. Residency is
    /// counted from accepted resident message words and labels in either
    /// mailbox mode.
    message_counts: InboxMessageCounts,
    /// Cached count of `InboxEntry::Signal` entries in `entries`. Mirrors the
    /// packed message count so `signal_len` and `signal_is_empty` stay O(1)
    /// instead of scanning the whole deque every scheduler slot. Every signal
    /// enqueue and dequeue updates it; a debug reconciliation against the O(n)
    /// scan (`scan_signal_len`) guards against a missed update.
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
    /// it inserted. Scanners check the scalar bound; the mixed mutation law
    /// reconciles the complete prefix and signal count without hot-path scans.
    signal_floor: usize,
    /// Nonrepeating receive-coordinate generation advanced by removals.
    ///
    /// Independent mailbox-await cursors and bounded native detaches retain
    /// physical indices outside the inbox's save-pointer adjustment. A
    /// committed removal conservatively invalidates those coordinates,
    /// including non-converting signals settled through `discard_signal_slot`.
    /// Reversible signal withdrawals leave this unchanged until settlement.
    removals: u64,
}

impl Inbox {
    /// Lend the exact published ordinary message retained by a receive trace.
    ///
    /// The epoch was minted by this inbox and never wraps. A deque removal or
    /// later insertion cannot redirect the bookmark to another message.
    #[doc(hidden)]
    pub fn with_selected_bookmarked_message<R>(
        &self,
        bookmark: SelectedInboxMessageBookmark,
        lend: impl FnOnce(ExecutionWord) -> R,
    ) -> Option<R> {
        let entries = if bookmark.priority {
            &self.priority_messages
        } else {
            &self.entries
        };
        entries
            .iter()
            .find_map(|entry| match entry {
                InboxEntry::Message {
                    term,
                    publication_epoch: Some(epoch),
                    ..
                } if *epoch == bookmark.epoch => Some(*term),
                _ => None,
            })
            .map(lend)
    }

    /// Reserve one cold-state builder placeholder before its source is moved.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque capacity refusal to its selected deferred-message terminal"
    )]
    pub fn try_reserve_deferred_message_signal(&mut self) -> Result<(), ()> {
        self.signal_count.checked_add(1).ok_or(())?;
        self.entries.try_reserve(1).map_err(|_| ())
    }

    /// Read the next deferred-message placeholder without removing it.
    #[doc(hidden)]
    pub fn next_deferred_message_signal(&self) -> Option<(usize, u64)> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let index = (self.signal_floor..self.entries.len())
            .find(|&index| matches!(self.entries[index], InboxEntry::Signal(_)))?;
        let InboxEntry::Signal(signal) = &self.entries[index] else {
            unreachable!("the selected deferred scan found a signal")
        };
        let Signal::DeferredMessage { id } = signal.as_ref() else {
            return None;
        };
        Some((index, *id))
    }

    /// Reserve the final one- or two-message replacement while the exact
    /// placeholder remains installed.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque capacity refusal to its selected deferred-message terminal"
    )]
    pub fn reserve_deferred_message_publication(
        &mut self,
        index: usize,
        id: u64,
        message_count: usize,
    ) -> Result<DeferredMessagePublicationReservation, ()> {
        if !(1..=2).contains(&message_count)
            || self.next_deferred_message_signal() != Some((index, id))
        {
            return Err(());
        }
        let after_counts = self
            .message_counts
            .checked_add(message_count, message_count)
            .ok_or(())?;
        let signal_count = self.signal_count.checked_sub(1).ok_or(())?;
        let removals = self
            .removals
            .checked_add(u64::from(message_count > 1))
            .ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        if self.entries.try_reserve(message_count - 1).is_err() {
            return Err(());
        }
        let snapshot = self.publication_snapshot();
        let final_state = InboxPublicationFinalState {
            entries_len: snapshot
                .entries_len
                .checked_add(message_count - 1)
                .ok_or(())?,
            entries_capacity: snapshot.entries_capacity,
            priority_messages_len: snapshot.priority_messages_len,
            priority_messages_capacity: snapshot.priority_messages_capacity,
            save_ptr: if index < snapshot.save_ptr {
                index
            } else {
                snapshot.save_ptr
            },
            priority_save_ptr: snapshot.priority_save_ptr,
            message_counts: after_counts.0,
            signal_count,
            signal_floor: snapshot
                .signal_floor
                .max(index)
                .checked_add(message_count)
                .ok_or(())?,
            removals,
        };
        Ok(DeferredMessagePublicationReservation {
            reservation: reservation.seal(snapshot),
            final_state,
            index,
            id,
            message_count,
        })
    }

    /// Cancel one unchanged deferred-message completion reservation.
    #[doc(hidden)]
    pub fn cancel_deferred_message_publication(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        reservation.reservation.validate(
            self,
            reservation.final_state,
            reservation
                .reservation
                .rollback
                .map(|_| reservation.final_state),
        )?;
        drop(reservation);
        Ok(())
    }

    /// Replace the retained placeholder with already-built resident messages.
    #[doc(hidden)]
    pub fn publish_deferred_messages(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
        messages: &[ExecutionWord],
    ) {
        assert_eq!(messages.len(), reservation.message_count);
        reservation
            .reservation
            .validate(
                self,
                reservation.final_state,
                reservation
                    .reservation
                    .rollback
                    .map(|_| reservation.final_state),
            )
            .expect("the deferred-message terminal retains its exclusive inbox reservation");
        let Some(InboxEntry::Signal(signal)) = self.entries.get(reservation.index) else {
            unreachable!("the deferred-message placeholder remains installed")
        };
        assert!(
            matches!(signal.as_ref(), Signal::DeferredMessage { id } if *id == reservation.id),
            "the deferred-message terminal retains its exact placeholder"
        );
        self.entries[reservation.index] = InboxEntry::Message {
            term: messages[0],
            token: ResidentInboxMsgToken::Undefined,
            publication_epoch: None,
        };
        for (offset, message) in messages.iter().copied().enumerate().skip(1) {
            self.entries.insert(
                reservation.index + offset,
                InboxEntry::Message {
                    term: message,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: None,
                },
            );
        }
        let final_state = reservation.final_state;
        reservation.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
    }

    /// Reserve the exact message conversion of one resident signal marker.
    pub(crate) fn reserve_resident_signal_fold_publication(
        &mut self,
        generation: core::num::NonZeroU64,
        priority: bool,
        root_count: usize,
        monitor_ref: Option<Ref>,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        if !(1..=2).contains(&root_count) {
            return Err(());
        }
        #[cfg(feature = "signal-fold-floor")]
        let index = (self.signal_floor..self.entries.len()).find(|&index| {
            matches!(
                &self.entries[index],
                InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::ResidentSignalFold {
                        generation: installed
                    } if *installed == generation)
            )
        });
        #[cfg(not(feature = "signal-fold-floor"))]
        let index = self.entries.iter().position(|entry| {
            matches!(
                entry,
                InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::ResidentSignalFold {
                        generation: installed
                    } if *installed == generation)
            )
        });
        let Some(index) = index else {
            return Err(());
        };
        let monitor_down = match monitor_ref {
            Some(monitor_ref) => {
                Some(ResidentMonitorDownMessageBox::try_new(monitor_ref).map_err(|_| ())?)
            }
            None => None,
        };
        let after_counts = self.message_counts.checked_add(1, root_count).ok_or(())?;
        let signal_count = self.signal_count.checked_sub(1).ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        if priority {
            self.priority_messages.try_reserve(1).map_err(|_| ())?;
        }
        let snapshot = self.publication_snapshot();
        let final_state = InboxPublicationFinalState {
            entries_len: if priority {
                snapshot.entries_len.checked_sub(1).ok_or(())?
            } else {
                snapshot.entries_len
            },
            entries_capacity: snapshot.entries_capacity,
            priority_messages_len: if priority {
                snapshot.priority_messages_len.checked_add(1).ok_or(())?
            } else {
                snapshot.priority_messages_len
            },
            priority_messages_capacity: snapshot.priority_messages_capacity,
            save_ptr: if priority && index < snapshot.save_ptr {
                snapshot.save_ptr.checked_sub(1).ok_or(())?
            } else if !priority && index < snapshot.save_ptr {
                index
            } else {
                snapshot.save_ptr
            },
            priority_save_ptr: if priority {
                0
            } else {
                snapshot.priority_save_ptr
            },
            message_counts: after_counts.0,
            signal_count,
            signal_floor: if priority {
                index.min(snapshot.entries_len.saturating_sub(1))
            } else {
                snapshot.signal_floor.max(index).checked_add(1).ok_or(())?
            },
            removals: if priority {
                snapshot.removals.checked_add(1).ok_or(())?
            } else {
                snapshot.removals
            },
        };
        Ok(ResidentSignalFoldPublicationReservation {
            reservation: reservation.seal(snapshot),
            final_state,
            index,
            generation,
            monitor_down,
            priority,
            root_count,
        })
    }

    /// Release an unchanged selected signal-fold publication reservation.
    pub(crate) fn cancel_resident_signal_fold_publication(
        &mut self,
        reservation: ResidentSignalFoldPublicationReservation,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        reservation.reservation.validate(
            self,
            reservation.final_state,
            reservation
                .reservation
                .rollback
                .map(|_| reservation.final_state),
        )?;
        drop(reservation);
        Ok(())
    }

    /// Replace one exact signal-fold marker with its built resident message.
    pub(crate) fn publish_resident_signal_fold(
        &mut self,
        reservation: ResidentSignalFoldPublicationReservation,
        term: ExecutionWord,
        token: ResidentInboxMsgToken,
    ) {
        assert_eq!(
            reservation.root_count,
            message_gc_root_count(&token),
            "one signal-fold reservation retains its exact message root shape"
        );
        reservation
            .reservation
            .validate(
                self,
                reservation.final_state,
                reservation
                    .reservation
                    .rollback
                    .map(|_| reservation.final_state),
            )
            .expect("one signal-fold terminal retains its inbox reservation");
        let entry = InboxEntry::Message {
            term,
            token: match reservation.monitor_down {
                Some(monitor_down) => {
                    ResidentInboxMsgToken::MonitorDown(monitor_down.install_token(token))
                }
                None => token,
            },
            publication_epoch: Some(reservation.reservation.epoch),
        };
        let Some(InboxEntry::Signal(placeholder)) = self.entries.get(reservation.index) else {
            unreachable!("one signal-fold terminal retains its exact marker")
        };
        assert!(matches!(
            placeholder.as_ref(),
            Signal::ResidentSignalFold {
                generation: installed
            } if *installed == reservation.generation
        ));
        if reservation.priority {
            let removed = self
                .entries
                .remove(reservation.index)
                .expect("one signal-fold priority terminal retains its marker");
            assert!(matches!(removed, InboxEntry::Signal(_)));
            self.priority_messages.push_back(entry);
        } else {
            self.entries[reservation.index] = entry;
        }
        let final_state = reservation.final_state;
        reservation.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
    }

    /// Remove one exact signal-fold marker after a non-converting terminal.
    pub(crate) fn discard_resident_signal_fold_placeholder(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> bool {
        #[cfg(feature = "signal-fold-floor")]
        let index = (self.signal_floor..self.entries.len()).find(|&index| {
            matches!(
                &self.entries[index],
                InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::ResidentSignalFold {
                        generation: installed
                    } if *installed == generation)
            )
        });
        #[cfg(not(feature = "signal-fold-floor"))]
        let index = self.entries.iter().position(|entry| {
            matches!(
                entry,
                InboxEntry::Signal(signal)
                    if matches!(
                        signal.as_ref(),
                        Signal::ResidentSignalFold {
                            generation: installed
                        } if *installed == generation
                    )
            )
        });
        let Some(index) = index else {
            return false;
        };
        let removed = self.remove_entry(index);
        assert!(matches!(removed, InboxEntry::Signal(_)));
        self.signal_count -= 1;
        self.signal_floor = self.signal_floor.min(index);
        true
    }

    pub(crate) fn seq_trace_generation_stamp(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.seq_trace_generation
            .as_ref()
            .map(crate::SeqTraceResetGeneration::stamp)
    }

    pub(crate) fn bind_seq_trace_generation(&mut self, service: crate::SeqTraceResetGeneration) {
        assert!(
            self.seq_trace_generation
                .as_ref()
                .is_none_or(|existing| existing.same_service(&service)),
            "an inbox binds only its exact VM generation service"
        );
        self.seq_trace_generation = Some(service);
    }

    /// Construct an empty inbox.
    pub fn new() -> Self {
        Self {
            seq_trace_generation: None,

            publication_identity: InboxPublicationIdentity::new(),
            entries: VecDeque::new(),
            same_owner_arrivals: Vec::new(),

            priority_messages: VecDeque::new(),
            save_ptr: 0,

            priority_save_ptr: 0,

            message_counts: InboxMessageCounts::default(),
            signal_count: 0,
            signal_floor: 0,
            removals: 0,
        }
    }

    fn prepare_same_owner_arrival_slot(&mut self) -> Option<SameOwnerArrivalSlotReservation> {
        let vacant = self
            .same_owner_arrivals
            .iter()
            .position(|slot| slot.payload.is_none());
        let (slot, generation, append_slot) = match vacant {
            Some(slot) => (
                slot,
                self.same_owner_arrivals[slot].generation.checked_add(1)?,
                false,
            ),
            None => {
                self.same_owner_arrivals.try_reserve(1).ok()?;
                (self.same_owner_arrivals.len(), 1, true)
            }
        };
        Some(SameOwnerArrivalSlotReservation {
            arrival: SameOwnerInboxArrival {
                inbox: Arc::downgrade(&self.publication_identity.brand),
                slot,
                generation,
            },
            append_slot,
        })
    }

    fn commit_same_owner_arrival_slot(
        &mut self,
        reservation: SameOwnerArrivalSlotReservation,
        placeholder: ExecutionWord,
    ) -> SameOwnerInboxArrival {
        let SameOwnerArrivalSlotReservation {
            arrival,
            append_slot,
        } = reservation;
        if append_slot {
            debug_assert_eq!(arrival.slot, self.same_owner_arrivals.len());
            self.same_owner_arrivals.push(SameOwnerInboxArrivalSlot {
                generation: arrival.generation,
                payload: Some(placeholder),
                installed: false,
            });
        } else {
            let row = &mut self.same_owner_arrivals[arrival.slot];
            debug_assert!(row.payload.is_none());
            row.generation = arrival.generation;
            row.payload = Some(placeholder);
            row.installed = false;
        }
        arrival
    }

    /// Preadmit one invisible receiver root and its original arrival storage.
    ///
    /// Only an ordinary sender whose original token effect is suppression with
    /// reset may use this path. Traced sends keep their detached staging path.
    /// `placeholder` is the receiver's owner-qualified nil. The producer admits
    /// the returned batch before copying, fills this exact slot, and commits
    /// that original arrival without another allocation.
    #[doc(hidden)]
    pub fn prepare_same_owner_arrival(
        &mut self,
        placeholder: ExecutionWord,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Option<(SameOwnerInboxArrival, PreparedResidentMessageBatch)> {
        let batch = PreparedOwnedBatch::try_with_capacity(1).ok()?;
        let reservation = self.prepare_same_owner_arrival_slot()?;
        let arrival = reservation.arrival.clone();
        Some((
            self.commit_same_owner_arrival_slot(reservation, placeholder),
            PreparedResidentMessageBatch {
                entry: Some(StagedEntry::ResidentMessage(ResidentStagedMessage {
                    source: ResidentStagedMessageSource::SameOwner(arrival),
                    token: ResidentStagedSeqTrace::Reset,
                    priority,
                    from,
                })),
                batch,
            },
        ))
    }

    /// Prepare an owner-local same-owner arrival directly in its final FIFO batch.
    ///
    /// The batch capacity is reserved before the receiver slot is changed. This
    /// variant is for the owner-local producer, which commits
    /// the prepared batch directly and does not need the recoverable typed
    /// message wrapper used by routed arrivals.
    #[doc(hidden)]
    pub fn prepare_owner_local_same_owner_arrival(
        &mut self,
        placeholder: ExecutionWord,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Option<(SameOwnerInboxArrival, crate::PreparedOwnerLocalArrivalBatch)> {
        let mut batch = PreparedOwnedBatch::try_with_capacity(1).ok()?;
        let reservation = self.prepare_same_owner_arrival_slot()?;
        let entry = StagedEntry::ResidentMessage(ResidentStagedMessage {
            source: ResidentStagedMessageSource::SameOwner(reservation.arrival.clone()),
            token: ResidentStagedSeqTrace::Reset,
            priority,
            from,
        });
        // The fresh capacity-one batch cannot reject this push. Keep even an
        // impossible stale-census refusal before publishing the receiver slot;
        // the sender's payload remains in its original caller root.
        if let Err(entry) = batch.try_push_prepared(entry) {
            drop(entry);
            return None;
        }
        let arrival = self.commit_same_owner_arrival_slot(reservation, placeholder);
        Some((
            arrival,
            crate::PreparedOwnerLocalArrivalBatch::from_batch(batch, 1, 0, 0, 0),
        ))
    }

    /// Qualify and lend the exact empty root slot before the copy commit.
    #[doc(hidden)]
    pub fn prepare_same_owner_arrival_install(
        &mut self,
        arrival: &SameOwnerInboxArrival,
    ) -> Option<PreparedSameOwnerInboxArrival<'_>> {
        if !self.owns_same_owner_arrival(arrival) {
            return None;
        }
        let slot = self.same_owner_arrivals.get_mut(arrival.slot)?;
        if slot.generation != arrival.generation || slot.installed {
            return None;
        }
        Some(PreparedSameOwnerInboxArrival {
            payload: slot.payload.as_mut()?,
            installed: &mut slot.installed,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Remove an unqueued empty preparation before the detached fallback.
    ///
    /// The producer must first recover its original uncommitted arrival batch.
    /// An installed root cannot be cancelled through this pre-copy operation.
    #[doc(hidden)]
    pub fn cancel_same_owner_arrival(&mut self, arrival: &SameOwnerInboxArrival) -> bool {
        if !self.owns_same_owner_arrival(arrival) {
            return false;
        }
        let Some(slot) = self.same_owner_arrivals.get_mut(arrival.slot) else {
            return false;
        };
        if slot.generation != arrival.generation || slot.installed || slot.payload.is_none() {
            return false;
        }
        slot.payload = None;
        true
    }

    fn owns_same_owner_arrival(&self, arrival: &SameOwnerInboxArrival) -> bool {
        std::ptr::eq(
            arrival.inbox.as_ptr(),
            Arc::as_ptr(&self.publication_identity.brand),
        )
    }

    fn same_owner_arrival_payload(&self, arrival: &SameOwnerInboxArrival) -> Option<ExecutionWord> {
        if !self.owns_same_owner_arrival(arrival) {
            return None;
        }
        let slot = self.same_owner_arrivals.get(arrival.slot)?;
        (slot.generation == arrival.generation && slot.installed)
            .then_some(slot.payload)
            .flatten()
    }

    fn retire_same_owner_arrival(&mut self, arrival: SameOwnerInboxArrival) {
        assert!(self.owns_same_owner_arrival(&arrival));
        let slot = self
            .same_owner_arrivals
            .get_mut(arrival.slot)
            .expect("a copied publication retains its original receiver root slot");
        assert_eq!(slot.generation, arrival.generation);
        assert!(slot.installed && slot.payload.is_some());
        slot.payload = None;
        slot.installed = false;
    }

    /// Return the private resident entry's layout without exposing its word
    /// fields or message variant.
    #[must_use]
    #[doc(hidden)]
    pub const fn resident_entry_layout() -> (usize, usize) {
        (
            std::mem::size_of::<InboxEntry>(),
            std::mem::align_of::<InboxEntry>(),
        )
    }

    fn publication_snapshot(&self) -> InboxPublicationSnapshot {
        InboxPublicationSnapshot {
            entries_len: self.entries.len(),
            entries_capacity: self.entries.capacity(),
            priority_messages_len: self.priority_messages.len(),
            priority_messages_capacity: self.priority_messages.capacity(),
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            message_counts: self.message_counts.0,
            signal_count: self.signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        }
    }

    #[cfg(test)]
    pub(crate) fn native_receive_snapshot_for_test(
        &self,
    ) -> impl Copy + std::fmt::Debug + Eq + use<> {
        self.publication_snapshot()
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
    #[doc(hidden)]
    pub fn reserve_message_insertion(
        &mut self,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        self.reserve_message_insertion_with_monitor(token, None, priority, root_count)
    }

    /// Reserve one reset-token message root directly in its final Inbox lane.
    ///
    /// This is the routes-disabled owner-local send boundary. The returned
    /// carrier owns the exact queue slot, root credit, publication epoch, and
    /// inline payload seat before a receiver graph copy is committed.
    #[doc(hidden)]
    pub fn prepare_owner_local_direct_message(
        &mut self,
        placeholder: ExecutionWord,
        priority: bool,
    ) -> Result<PreparedOwnerLocalDirectMessage, InboxMessageInsertionReservationRejection> {
        let reservation =
            self.reserve_message_insertion(InboxMessageTokenPurpose::Reset, priority, 1)?;
        Ok(PreparedOwnerLocalDirectMessage {
            reservation,
            payload: placeholder,
            installed: false,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Reserve the existing alias signal before a stopped-peer graph copy.
    /// The borrowed Inbox keeps its exact publication credit unchanged.
    ///
    /// # Errors
    /// Returns before copy on counter, storage or publication refusal.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_owner_local_alias_signal(
        &mut self,
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
    ) -> Result<PreparedOwnerLocalAliasSignal<'_>, ()> {
        let after_signal_count = self.signal_count.checked_add(1).ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        self.entries.try_reserve(1).map_err(|_| ())?;
        let snapshot = self.publication_snapshot();
        let final_state = snapshot.after_signal(after_signal_count).ok_or(())?;
        let credit = ResidentSignalPublicationCredit {
            reservation: reservation.seal(snapshot),
            after_signal_count,
            final_state,
        };
        self.validate_resident_signal_credit(&credit)
            .map_err(|_| ())?;
        let target = PreparedSignalTarget::One {
            storage: PreparedSignalTarget::storage(),
            purpose: PreparedOneRootSignal::AliasMessage {
                alias,
                from,
                token: PreparedScalarMessageToken::Reset,
                priority,
            },
        };
        Ok(PreparedOwnerLocalAliasSignal {
            inbox: self,
            credit,
            target,
        })
    }

    /// Reserve one delivered monitor `DOWN` message with its exact reference.
    ///
    /// The private scalar carrier is allocated before publication authority is
    /// consumed. A later demonitor flush can therefore identify and remove the
    /// installed message without opening the resident term heap or allocating.
    ///
    /// # Errors
    ///
    /// Returns before changing the inbox when the cold identity carrier, deque
    /// slot, publication reservation, or packed root counter cannot be
    /// prepared.
    #[doc(hidden)]
    pub fn reserve_monitor_down_message_insertion(
        &mut self,
        monitor_ref: Ref,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        let monitor_down = ResidentMonitorDownMessageBox::try_new(monitor_ref)
            .map_err(InboxMessageInsertionReservationRejection::Allocation)?;
        self.reserve_message_insertion_with_monitor(token, Some(monitor_down), priority, root_count)
    }

    fn reserve_message_insertion_with_monitor(
        &mut self,
        token: InboxMessageTokenPurpose,
        monitor_down: Option<ResidentMonitorDownMessageBox>,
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
            monitor_down,
            priority,
            root_count,
        })
    }

    /// Cancel one still-current scheduler-built mailbox reservation.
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
    #[doc(hidden)]
    #[allow(
        clippy::boxed_local,
        reason = "this preallocated exact source slot transfers into inbox storage without resizing"
    )]
    pub fn publish_reserved_messages(
        &mut self,
        reservation: InboxMessageInsertionReservation,
        roots: Box<[ExecutionWord]>,
        _unused: Option<()>,
    ) {
        let InboxMessageInsertionReservation {
            credit,
            token: token_purpose,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        assert_eq!(roots.len(), root_count);
        let term = roots[0];
        let token = match token_purpose {
            InboxMessageTokenPurpose::Preserve => ResidentInboxMsgToken::Undefined,
            InboxMessageTokenPurpose::Reset => ResidentInboxMsgToken::Nil,
            InboxMessageTokenPurpose::Install(metadata) => {
                ResidentInboxMsgToken::Token(metadata.into_resident(roots[1]))
            }
        };
        let token = match monitor_down {
            Some(monitor_down) => {
                ResidentInboxMsgToken::MonitorDown(monitor_down.install_token(token))
            }
            None => token,
        };
        self.publish_reserved_message_entry(credit, priority, term, token);
    }

    /// Publish one inline owner-local root into its exact preadmitted lane.
    #[doc(hidden)]
    pub fn publish_owner_local_direct_message(
        &mut self,
        prepared: PreparedOwnerLocalDirectMessage,
    ) -> SelectedInboxMessageBookmark {
        let PreparedOwnerLocalDirectMessage {
            reservation,
            payload,
            installed,
            _thread_bound: _,
        } = prepared;
        assert!(installed, "a direct Inbox message retains its copied root");
        let bookmark = reservation.selected_message_bookmark();
        let InboxMessageInsertionReservation {
            credit,
            token,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        assert_eq!(root_count, 1);
        assert!(matches!(token, InboxMessageTokenPurpose::Reset));
        assert!(monitor_down.is_none());
        self.publish_reserved_message_entry(credit, priority, payload, ResidentInboxMsgToken::Nil);
        bookmark
    }

    fn publish_reserved_message_entry(
        &mut self,
        credit: ResidentInboxPublicationCredit,
        priority: bool,
        term: ExecutionWord,
        mut token: ResidentInboxMsgToken,
    ) {
        credit
            .reservation
            .validate(
                self,
                credit.final_state,
                credit.reservation.rollback.and_then(|rollback| {
                    rollback
                        .snapshot
                        .after_message(priority, credit.after_counts)
                }),
            )
            .expect("an exclusive destination retains its mailbox reservation");
        if let Some(service) = &self.seq_trace_generation {
            token.admit_seq_trace_destination(service);
        }
        let entry = InboxEntry::Message {
            term,
            token,
            publication_epoch: Some(credit.reservation.epoch),
        };
        if priority {
            self.priority_messages.push_back(entry);
        } else {
            self.entries.push_back(entry);
        }
        let final_state = credit.final_state;
        credit.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
    }

    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    pub(crate) fn prepare_resident_message_publication(
        &mut self,
        placeholder: ExecutionWord,
        message: ResidentStagedMessage,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        let placeholder = if let ResidentStagedMessageSource::SameOwner(arrival) = &message.source {
            let Some(payload) = self.same_owner_arrival_payload(arrival) else {
                return Err(ResidentInboxPublicationPreparationError::StaleSameOwner { message });
            };
            payload
        } else {
            placeholder
        };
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
            source,
            token,
            priority,
            from,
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
            source,
            payload: placeholder,
            token,
            priority,
            from,
            _thread_bound: std::marker::PhantomData,
        })
    }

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

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_call_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentCallTraceRecipe,
    ) -> Result<
        PrevalidatedResidentCallTracePublication,
        ResidentCallTracePublicationPreparationFailure,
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
                    return Err(ResidentCallTracePublicationPreparationFailure::Retry(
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
                    return Err(ResidentCallTracePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (roots, plan, tracee, timestamp, shape) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(ResidentCallTracePlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentCallTracePublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentCallTracePlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentCallTracePublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentCallTracePublication {
            reservation,
            roots: Some(roots),
            plan: Some(plan),
            tracee,
            timestamp,
            shape,
            output,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_seq_trace_receive_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSeqTraceReceiveRecipe,
    ) -> Result<
        PrevalidatedResidentSeqTraceReceivePublication,
        ResidentSeqTraceReceivePublicationPreparationFailure,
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
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Retry(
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
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let generation = recipe.generation.clone();
        let (roots, plan, last_count, serial, sender, receiver, timestamp) =
            match recipe.into_prepared_parts() {
                Ok(parts) => parts,
                Err(ResidentSeqTraceReceivePlanPreparationFailure::Retry(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(ResidentSeqTraceReceivePlanPreparationFailure::Fatal(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        Ok(PrevalidatedResidentSeqTraceReceivePublication {
            reservation,
            generation,
            roots: Some(roots),
            plan: Some(plan),
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            output,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_send_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSendTraceRecipe,
    ) -> Result<
        PrevalidatedResidentSendTracePublication,
        ResidentSendTracePublicationPreparationFailure,
    > {
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSendTracePublicationPreparationFailure::Retry(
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
                    return Err(ResidentSendTracePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (roots, plan, tracee, target, operation, timestamp) = match recipe.into_prepared_parts()
        {
            Ok(parts) => parts,
            Err(ResidentSendTracePlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentSendTracePublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentSendTracePlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentSendTracePublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentSendTracePublication {
            reservation,
            roots: Some(roots),
            plan: Some(plan),
            tracee,
            target,
            operation,
            timestamp,
            output: placeholder,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_seq_trace_send_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSeqTraceSendRecipe,
    ) -> Result<
        PrevalidatedResidentSeqTraceSendPublication,
        ResidentSeqTraceSendPublicationPreparationFailure,
    > {
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Retry(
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
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let generation = recipe.generation.clone();
        let (roots, plan, last_count, serial, sender, receiver, timestamp) =
            match recipe.into_prepared_parts() {
                Ok(parts) => parts,
                Err(ResidentSeqTraceSendPlanPreparationFailure::Retry(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(ResidentSeqTraceSendPlanPreparationFailure::Fatal(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        Ok(PrevalidatedResidentSeqTraceSendPublication {
            reservation,
            generation,
            roots: Some(roots),
            plan: Some(plan),
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            output: placeholder,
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
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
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
        if let Err(error) = self.entries.try_reserve(1) {
            return Err(ResidentSignalPublicationPreparationError::Allocation { error, recipe });
        }
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(after_signal_count) else {
            return Err(ResidentSignalPublicationPreparationError::CounterOverflow { recipe });
        };
        let reservation = reservation.seal(snapshot);
        recipe.retain_scalar_contract();
        let (roots, target) = recipe.into_prepared_signal();
        Ok(PreparedResidentSignalPublication {
            credit: ResidentSignalPublicationCredit {
                reservation,
                after_signal_count,
                final_state,
            },
            roots,
            target,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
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
        if self.entries.try_reserve(1).is_err() {
            return Err(ResidentIdentitySignalPublicationPreparationError::Allocation { signal });
        }
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(after_signal_count) else {
            return Err(
                ResidentIdentitySignalPublicationPreparationError::CounterOverflow { signal },
            );
        };
        Ok(PreparedResidentSignalPublication {
            credit: ResidentSignalPublicationCredit {
                reservation: reservation.seal(snapshot),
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

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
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
            StagedEntry::ResidentCallTrace(recipe) => self
                .prepare_resident_call_trace_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::CallTrace)
                .map_err(|failure| match failure {
                    ResidentCallTracePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentCallTrace(recipe),
                        )
                    }
                    ResidentCallTracePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentCallTrace(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentSendTrace(recipe) => self
                .prepare_resident_send_trace_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SendTrace)
                .map_err(|failure| match failure {
                    ResidentSendTracePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSendTrace(recipe),
                        )
                    }
                    ResidentSendTracePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSendTrace(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentSeqTraceSend(recipe) => self
                .prepare_resident_seq_trace_send_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SeqTraceSend)
                .map_err(|failure| match failure {
                    ResidentSeqTraceSendPublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSeqTraceSend(recipe),
                        )
                    }
                    ResidentSeqTraceSendPublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSeqTraceSend(recipe),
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
            StagedEntry::ResidentSeqTraceReceive(recipe) => self
                .prepare_resident_seq_trace_receive_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SeqTraceReceive)
                .map_err(|failure| match failure {
                    ResidentSeqTraceReceivePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSeqTraceReceive(recipe),
                        )
                    }
                    ResidentSeqTraceReceivePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSeqTraceReceive(recipe),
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
        }
    }
}

impl Inbox {
    /// Validate one message credit before any root or source enters transit.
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
    #[doc(hidden)]
    pub(crate) fn prevalidate_resident_message_publication(
        &self,
        publication: PreparedResidentInboxPublication,
    ) -> Result<PrevalidatedResidentInboxPublication, ResidentInboxPublicationCreditRejection> {
        self.validate_resident_message_publication(&publication)?;
        let PreparedResidentInboxPublication {
            credit,
            source,
            payload,
            token,
            priority,
            from,
            _thread_bound: _,
        } = publication;
        Ok(PrevalidatedResidentInboxPublication {
            credit,
            source,
            payload,
            token,
            priority,
            from,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Validate one signal credit before any root or source enters transit.
    fn validate_resident_signal_credit(
        &self,
        credit: &ResidentSignalPublicationCredit,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        credit.reservation.validate(
            self,
            credit.final_state,
            credit
                .reservation
                .rollback
                .and_then(|rollback| rollback.snapshot.after_signal(credit.after_signal_count)),
        )
    }

    /// Validate one signal credit before any root or source enters transit.
    fn validate_resident_signal_publication(
        &self,
        publication: &PreparedResidentSignalPublication,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        self.validate_resident_signal_credit(&publication.credit)
    }

    /// Validate one signal credit before any root or source enters transit.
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
                mut entry,
                priority,
                from: _,
                event_generation,
                same_owner_arrival,
            } => {
                if let Some(arrival) = same_owner_arrival {
                    self.retire_same_owner_arrival(arrival);
                }
                if event_generation
                    .as_ref()
                    .is_some_and(|stamp| !stamp.is_current())
                {
                    // This event never enters the queue. Release its sole
                    // publication seat without applying the insertion counts.
                    credit.reservation.finish();
                    drop(entry);
                    return retirement_incident;
                }
                if let (Some(service), InboxEntry::Message { token, .. }) =
                    (&self.seq_trace_generation, &mut entry)
                {
                    token.admit_seq_trace_destination(service);
                }
                if priority {
                    self.priority_messages.push_back(entry);
                } else {
                    self.entries.push_back(entry);
                }
                let final_state = credit.final_state;
                credit.reservation.finish();
                final_state
            }
            SchedulerResidentInboxPostcommitKind::Signal { credit, mut signal } => {
                if let Some(service) = &self.seq_trace_generation {
                    match signal.as_mut() {
                        Signal::AliasMsg { token, .. } => {
                            token.admit_seq_trace_destination(service)
                        }
                        Signal::Exit {
                            trace_token: Some(token),
                            ..
                        } => token.metadata.admit_destination(service),
                        _ => {}
                    }
                }
                self.entries.push_back(InboxEntry::Signal(signal));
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

    /// Preallocate and copy the rootless relationship suffix visible to exit.
    pub(crate) fn prepare_selected_exit_relationships(
        &self,
    ) -> Result<Vec<SelectedQueuedExitRelationship>, std::collections::TryReserveError> {
        let count = self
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
    pub(crate) fn prepare_selected_exit_system_tasks(
        &self,
    ) -> Result<Vec<SelectedQueuedExitSystemTask>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .filter(|signal| matches!(signal, Signal::SystemTask { .. }))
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
    pub(crate) fn prepare_selected_exit_reply_order(
        &self,
    ) -> Result<Vec<SelectedQueuedExitReplyOrder>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .try_fold(0usize, |count, signal| {
                count.checked_add(match signal {
                    Signal::SystemTask { .. }
                    | Signal::ProcessBooleanQuery { .. }
                    | Signal::ProcessFlagRequest { .. }
                    | Signal::ResetSeqTrace { .. }
                    | Signal::NativeInfoRequest { .. }
                    | Signal::InternalSystemTask { .. } => 1,
                    Signal::ProcessSuspensionRequest { tag_reply, .. } => {
                        1 + usize::from(tag_reply.is_some())
                    }
                    _ => 0,
                })
            })
            .unwrap_or(usize::MAX);
        let mut order = Vec::new();
        order.try_reserve_exact(count)?;
        order.extend(self.signal_iter().flat_map(|signal| {
            let scalar = Some(SelectedQueuedExitReplyOrder::ProcessLiveness);
            match signal {
                Signal::SystemTask { .. } => [Some(SelectedQueuedExitReplyOrder::SystemTask), None],
                Signal::GroupLeaderRequest { .. }
                | Signal::ProcessBooleanQuery { .. }
                | Signal::ProcessFlagRequest { .. }
                | Signal::ResetSeqTrace { .. }
                | Signal::NativeInfoRequest { .. }
                | Signal::InternalSystemTask { .. } => [scalar, None],
                Signal::ProcessSuspensionRequest { tag_reply, .. } => [
                    scalar,
                    tag_reply
                        .as_ref()
                        .map(|_| SelectedQueuedExitReplyOrder::ProcessLiveness),
                ],
                _ => [None, None],
            }
            .into_iter()
            .flatten()
        }));
        Ok(order)
    }

    /// Count queued ordered-liveness requests before owner exit mutates state.
    pub(crate) fn prepare_selected_exit_process_liveness_count(&self) -> usize {
        self.signal_iter()
            .map(|signal| match signal {
                Signal::GroupLeaderRequest { .. }
                | Signal::ProcessBooleanQuery { .. }
                | Signal::ProcessFlagRequest { .. }
                | Signal::ResetSeqTrace { .. }
                | Signal::NativeInfoRequest { .. }
                | Signal::InternalSystemTask { .. } => 1,
                Signal::ProcessSuspensionRequest { tag_reply, .. } => {
                    1 + usize::from(tag_reply.is_some())
                }
                _ => 0,
            })
            .sum()
    }

    pub(crate) fn prepare_selected_exit_trace_change_count(&self) -> usize {
        self.signal_iter()
            .filter(|signal| matches!(signal, Signal::SelectedTraceChange { .. }))
            .count()
    }

    pub(crate) fn commit_selected_exit_trace_changes(
        &mut self,
        expected: usize,
        retired: &mut Vec<crate::SelectedTraceChangeRequest>,
    ) {
        let initial = retired.len();
        assert!(
            retired.capacity().saturating_sub(initial) >= expected,
            "trace-change retirement capacity is prepared before exit"
        );
        let mut index = 0;
        while index < self.entries.len() {
            if !matches!(
                &self.entries[index],
                InboxEntry::Signal(signal)
                    if matches!(&**signal, Signal::SelectedTraceChange { .. })
            ) {
                index += 1;
                continue;
            }
            let InboxEntry::Signal(signal) =
                self.entries.remove(index).expect("trace-change exit index")
            else {
                unreachable!("trace-change preflight selected one signal");
            };
            let Signal::SelectedTraceChange { request } = *signal else {
                unreachable!("trace-change preflight selected its exact request");
            };
            retired.push(request);
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
        }
        assert_eq!(
            retired.len() - initial,
            expected,
            "trace-change exit census remains exact"
        );
        self.signal_floor = self
            .entries
            .iter()
            .position(|entry| matches!(entry, InboxEntry::Signal(_)))
            .unwrap_or(self.entries.len());
    }

    /// Count queued ordered introspection requests before owner exit mutates
    /// state. Each request already retains one default-`undefined` caller reply.
    pub(crate) fn prepare_selected_exit_introspect_count(&self) -> usize {
        self.signal_iter()
            .filter(|signal| matches!(signal, Signal::IntrospectRequest { .. }))
            .count()
    }

    /// Remove the exact preflighted relationship suffix without allocating.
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
                        Signal::GroupLeaderRequest { .. } | Signal::ProcessBooleanQuery { .. } | Signal::ProcessFlagRequest { .. } | Signal::ResetSeqTrace { .. } | Signal::NativeInfoRequest { .. } | Signal::InternalSystemTask { .. } | Signal::ProcessSuspensionRequest { .. }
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
                Signal::ProcessSuspensionRequest {
                    reply, tag_reply, ..
                } => {
                    if let Some(tag) = tag_reply {
                        replies.push(tag);
                    }
                    reply
                }
                Signal::ProcessBooleanQuery { reply, .. }
                | Signal::ProcessFlagRequest { reply, .. }
                | Signal::ResetSeqTrace { reply }
                | Signal::NativeInfoRequest { reply }
                | Signal::InternalSystemTask { reply, .. } => reply,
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

    // -- internal helpers ---------------------------------------------------

    /// Scan ordinary messages without crossing an unfinished arrival placeholder.
    #[inline]
    fn first_message_index_from(&self, start: usize) -> Option<usize> {
        for index in start..self.entries.len() {
            match &self.entries[index] {
                InboxEntry::Message { .. } => return Some(index),
                InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::DeferredMessage { .. }) =>
                {
                    return None;
                }
                InboxEntry::Signal(_) => {}
            }
        }
        None
    }

    /// Preserve the unresolved coordinate when a receive exhausts its visible prefix.
    fn ordinary_receive_scan_end(&self, start: usize) -> usize {
        (start..self.entries.len()).find(|&index| matches!(
            &self.entries[index],
            InboxEntry::Signal(signal) if matches!(signal.as_ref(), Signal::DeferredMessage { .. })
        )).unwrap_or(self.entries.len())
    }

    #[inline]
    fn remove_message_counts(&mut self, count: usize, gc_roots: usize) {
        self.message_counts.remove(count, gc_roots);
    }

    // -- message side -------------------------------------------------------

    /// Reset queued sequential-trace tokens while retaining message and
    /// monitor-down ownership. Removed live labels leave the root inventory.
    pub fn clear_message_tokens(&mut self) {
        let mut removed_roots = 0;
        for entry in self
            .entries
            .iter_mut()
            .chain(self.priority_messages.iter_mut())
        {
            match entry {
                InboxEntry::Message { token, .. } => {
                    removed_roots += token.reset_seq_trace();
                }
                InboxEntry::Signal(signal) => match signal.as_mut() {
                    Signal::AliasMsg { token, .. } => {
                        token.reset_seq_trace();
                    }
                    Signal::Exit { trace_token, .. } => {
                        *trace_token = None;
                    }
                    _ => {}
                },
            }
        }
        self.remove_message_counts(0, removed_roots);
    }

    /// Retire only tokens invalidated by the exact VM generation service.
    pub(crate) fn clear_stale_seq_trace_tokens(&mut self) {
        let mut removed_roots = 0;
        for entry in self
            .entries
            .iter_mut()
            .chain(self.priority_messages.iter_mut())
        {
            match entry {
                InboxEntry::Message { token, .. } => removed_roots += token.reset_stale_seq_trace(),
                InboxEntry::Signal(signal) => Self::clear_stale_signal_token(signal),
            }
        }
        self.remove_message_counts(0, removed_roots);
    }

    fn clear_stale_signal_token(signal: &mut Signal) {
        match signal {
            Signal::AliasMsg { token, .. } => {
                token.reset_stale_seq_trace();
            }
            Signal::Exit { trace_token, .. }
                if trace_token
                    .as_ref()
                    .is_some_and(|token| !token.is_current()) =>
            {
                *trace_token = None;
            }
            _ => {}
        }
    }

    /// Number of queued messages (excludes signals).
    pub fn message_len(&self) -> usize {
        self.message_counts.message_len()
    }

    /// Exact resident payload and live-label counts without exposing entries.
    pub(crate) fn resident_root_counts(&self) -> (usize, usize) {
        let pending = self
            .same_owner_arrivals
            .iter()
            .filter(|slot| slot.payload.is_some())
            .count();
        let payloads = self
            .message_counts
            .message_len()
            .checked_add(pending)
            .expect("resident inbox pending payload count overflowed");
        let roots = self
            .message_counts
            .gc_root_count()
            .checked_add(pending)
            .expect("resident inbox pending root count overflowed");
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
    pub(crate) fn resident_signal_root_counts(&self, mut count: impl FnMut(InboxRootKind)) {
        for signal in self.signal_iter() {
            signal.execution_root_count(|kind| count(inbox_signal_root_kind(kind)));
        }
    }

    /// Messages visible in this process's resident inbox.
    ///
    /// The default profile also includes its producer staging buffer. Selected
    /// callers which need accepted but not yet folded arrivals must combine
    /// this value with the process's arrival-owner claim under its exact lease.
    pub fn pending_message_len(&self) -> usize {
        self.message_len()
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
        if self.priority_save_ptr < self.priority_messages.len() {
            return true;
        }
        self.first_message_index_from(self.save_ptr).is_some()
    }

    fn receive_generation(
        &self,
    ) -> Result<core::num::NonZeroU64, ResidentReceiveCandidateRejection> {
        self.removals
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
            .ok_or(ResidentReceiveCandidateRejection::GenerationExhausted)
    }

    fn bump_receive_generation(&mut self) -> Result<(), ResidentReceiveCandidateRejection> {
        self.removals = self
            .removals
            .checked_add(1)
            .ok_or(ResidentReceiveCandidateRejection::GenerationExhausted)?;
        Ok(())
    }

    /// Start an independent selected native-mailbox scan.
    #[doc(hidden)]
    pub(crate) fn resident_mailbox_await_cursor(
        &self,
    ) -> Result<ResidentMailboxAwaitCursor, ResidentReceiveCandidateRejection> {
        Ok(ResidentMailboxAwaitCursor {
            priority: 0,
            ordinary: 0,
            generation: self.receive_generation()?,
        })
    }

    /// Select the next message for one independent native-mailbox scan.
    ///
    /// Priority messages always precede ordinary messages. Neither BEAM save
    /// pointer participates in selection or changes as a side effect.
    pub(crate) fn next_resident_mailbox_await_candidate(
        &self,
        cursor: &mut ResidentMailboxAwaitCursor,
    ) -> Result<Option<ResidentMailboxAwaitCandidate>, ResidentReceiveCandidateRejection> {
        let generation = self.receive_generation()?;
        if cursor.generation != generation {
            cursor.priority = 0;
            cursor.ordinary = 0;
            cursor.generation = generation;
        }
        if cursor.priority < self.priority_messages.len() {
            let candidate = ResidentMailboxAwaitCandidate {
                lane: ResidentReceiveLane::Priority,
                index: cursor.priority,
                generation,
            };
            self.validate_resident_mailbox_await_candidate(&candidate)?;
            return Ok(Some(candidate));
        }
        let Some(index) = self.first_message_index_from(cursor.ordinary) else {
            cursor.ordinary = self.ordinary_receive_scan_end(cursor.ordinary);
            return Ok(None);
        };
        let candidate = ResidentMailboxAwaitCandidate {
            lane: ResidentReceiveLane::Ordinary,
            index,
            generation,
        };
        self.validate_resident_mailbox_await_candidate(&candidate)?;
        Ok(Some(candidate))
    }

    fn validate_resident_mailbox_await_candidate(
        &self,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<&InboxEntry, ResidentReceiveCandidateRejection> {
        if self.receive_generation()? != candidate.generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get(candidate.index),
        }
        .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        if !matches!(entry, InboxEntry::Message { .. }) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        Ok(entry)
    }

    /// Advance only the independent native-mailbox scan cursor.
    pub(crate) fn advance_resident_mailbox_await_candidate(
        &self,
        cursor: &mut ResidentMailboxAwaitCursor,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        self.validate_resident_mailbox_await_candidate(candidate)?;
        match candidate.lane {
            ResidentReceiveLane::Priority => cursor.priority = candidate.index + 1,
            ResidentReceiveLane::Ordinary => cursor.ordinary = candidate.index + 1,
        }
        Ok(())
    }

    /// Lend one independently selected native-mailbox candidate without moving
    /// either payload or sequential-trace label.
    pub(crate) fn with_resident_mailbox_await_candidate_words<R>(
        &self,
        candidate: &ResidentMailboxAwaitCandidate,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let entry = self.validate_resident_mailbox_await_candidate(candidate)?;
        let InboxEntry::Message { term, token, .. } = entry else {
            unreachable!("a validated mailbox-await candidate remains a message")
        };
        Ok(lend(*term, token.live_trace_parts()))
    }

    /// Move one matched payload into its process-owned await slot and leave a
    /// nil placeholder at the exact mailbox coordinate.
    pub(crate) fn claim_resident_mailbox_await_candidate(
        &mut self,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<ExecutionWord, ResidentReceiveCandidateRejection> {
        self.validate_resident_mailbox_await_candidate(candidate)?;
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get_mut(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get_mut(candidate.index),
        }
        .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let InboxEntry::Message { term, .. } = entry else {
            return Err(ResidentReceiveCandidateRejection::Stale);
        };
        Ok(std::mem::replace(
            term,
            dreamvm_term::execution_word_proof().nil(),
        ))
    }

    /// Remove one matched native-fiber ref candidate after its payload and
    /// live trace label have become owned. Claim and commit are adjacent, so
    /// no allocation or scheduler yield can expose the temporary nil root.
    pub(crate) fn commit_resident_native_ref_candidate(
        &mut self,
        candidate: ResidentMailboxAwaitCandidate,
    ) -> Result<ResidentInboxMsgToken, ResidentReceiveCandidateRejection> {
        let _source = self.claim_resident_mailbox_await_candidate(&candidate)?;
        Ok(self.commit_resident_mailbox_await_candidate(candidate))
    }

    /// Commit one exact native-mailbox removal without resetting bytecode
    /// receive state.
    pub(crate) fn commit_resident_mailbox_await_candidate(
        &mut self,
        candidate: ResidentMailboxAwaitCandidate,
    ) -> ResidentInboxMsgToken {
        let entry = self
            .validate_resident_mailbox_await_candidate(&candidate)
            .expect("a prepared native-mailbox candidate remains exact through commit");
        let InboxEntry::Message { term, .. } = entry else {
            unreachable!("a validated native-mailbox candidate remains a message")
        };
        assert_eq!(
            *term,
            dreamvm_term::execution_word_proof().nil(),
            "a claimed native-mailbox coordinate retains its nil placeholder"
        );
        let removed = match candidate.lane {
            ResidentReceiveLane::Priority => {
                let removed = self
                    .priority_messages
                    .remove(candidate.index)
                    .expect("the prepared priority await candidate remains installed");
                let InboxEntry::Message { token, .. } = &removed else {
                    unreachable!("the prepared priority await candidate remains a message")
                };
                self.remove_message_counts(1, message_gc_root_count(token));
                if candidate.index < self.priority_save_ptr {
                    self.priority_save_ptr -= 1;
                }
                removed
            }
            ResidentReceiveLane::Ordinary => {
                let removed = self
                    .entries
                    .remove(candidate.index)
                    .expect("the prepared ordinary await candidate remains installed");
                let InboxEntry::Message { token, .. } = &removed else {
                    unreachable!("the prepared ordinary await candidate remains a message")
                };
                self.remove_message_counts(1, message_gc_root_count(token));
                if candidate.index < self.save_ptr {
                    self.save_ptr -= 1;
                }
                if candidate.index < self.signal_floor {
                    self.signal_floor -= 1;
                }
                removed
            }
        };
        self.bump_receive_generation()
            .expect("a prepared mailbox-await generation remains advanceable");
        let InboxEntry::Message { token, .. } = removed else {
            unreachable!("the committed mailbox-await candidate remains a message")
        };
        token
    }

    /// Install the exact selected receive candidate into an already-reserved
    /// interpreter root slot.
    ///
    /// The mailbox retains its payload root. Copying the word into `target`
    /// makes that register the second declared resident root while the returned
    /// scalar candidate is active. No payload or label is returned to the
    /// caller, and this operation never changes either selective cursor.
    #[doc(hidden)]
    pub fn install_current_resident_receive_candidate(
        &self,
        target: &mut ExecutionWord,
    ) -> Result<Option<ResidentReceiveCandidate>, ResidentReceiveCandidateRejection> {
        let generation = self.receive_generation()?;
        let (lane, index, entry) = if self.priority_save_ptr < self.priority_messages.len() {
            let index = self.priority_save_ptr;
            (
                ResidentReceiveLane::Priority,
                index,
                self.priority_messages
                    .get(index)
                    .expect("the selected priority receive candidate remains in bounds"),
            )
        } else {
            let Some(index) = self.first_message_index_from(self.save_ptr) else {
                return Ok(None);
            };
            (
                ResidentReceiveLane::Ordinary,
                index,
                self.entries
                    .get(index)
                    .expect("the selected ordinary receive candidate remains in bounds"),
            )
        };
        let InboxEntry::Message { term, .. } = entry else {
            unreachable!("a selected receive coordinate identifies one message")
        };
        *target = *term;
        Ok(Some(ResidentReceiveCandidate {
            lane,
            index,
            generation,
        }))
    }

    fn validate_resident_receive_candidate(
        &self,
        candidate: &ResidentReceiveCandidate,
    ) -> Result<&InboxEntry, ResidentReceiveCandidateRejection> {
        if self.receive_generation()? != candidate.generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let current = if self.priority_save_ptr < self.priority_messages.len() {
            Some((ResidentReceiveLane::Priority, self.priority_save_ptr))
        } else {
            self.first_message_index_from(self.save_ptr)
                .map(|index| (ResidentReceiveLane::Ordinary, index))
        };
        if current != Some((candidate.lane, candidate.index)) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get(candidate.index),
        }
        .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        if !matches!(entry, InboxEntry::Message { .. }) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        Ok(entry)
    }

    pub(crate) fn current_resident_receive_candidate(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Result<ResidentReceiveCandidate, ResidentReceiveCandidateRejection> {
        if self.receive_generation()? != generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let (lane, index) = if self.priority_save_ptr < self.priority_messages.len() {
            (ResidentReceiveLane::Priority, self.priority_save_ptr)
        } else {
            (
                ResidentReceiveLane::Ordinary,
                self.first_message_index_from(self.save_ptr)
                    .ok_or(ResidentReceiveCandidateRejection::Stale)?,
            )
        };
        let candidate = ResidentReceiveCandidate {
            lane,
            index,
            generation,
        };
        self.validate_resident_receive_candidate(&candidate)?;
        Ok(candidate)
    }

    /// Return the exact current selected receive coordinate without lending
    /// its payload.
    ///
    /// This is the process-private half of the BEAM-fiber receive terminal.
    /// The complete scheduler root inventory immediately consumes the scalar
    /// coordinate through `ProcessTermContext`; no mailbox word or label may
    /// cross the process boundary.
    pub(crate) fn next_resident_receive_candidate(
        &self,
    ) -> Result<Option<ResidentReceiveCandidate>, ResidentReceiveCandidateRejection> {
        let generation = self.receive_generation()?;
        let (lane, index) = if self.priority_save_ptr < self.priority_messages.len() {
            (ResidentReceiveLane::Priority, self.priority_save_ptr)
        } else {
            let Some(index) = self.first_message_index_from(self.save_ptr) else {
                return Ok(None);
            };
            (ResidentReceiveLane::Ordinary, index)
        };
        let candidate = ResidentReceiveCandidate {
            lane,
            index,
            generation,
        };
        self.validate_resident_receive_candidate(&candidate)?;
        Ok(Some(candidate))
    }

    /// Advance past one exact selected receive candidate without allocating.
    #[doc(hidden)]
    pub fn advance_resident_receive_candidate(
        &mut self,
        candidate: &ResidentReceiveCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        self.validate_resident_receive_candidate(candidate)?;
        match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_save_ptr = candidate.index + 1,
            ResidentReceiveLane::Ordinary => self.save_ptr = candidate.index + 1,
        }
        Ok(())
    }

    /// Lend the exact current payload and optional live label without removal.
    ///
    /// The callback is used only by the scheduler's complete running-root
    /// transaction. The scalar candidate selects and validates the mailbox
    /// payload directly, so later writes to the interpreter's match register
    /// cannot redirect removal. The callback may form one same-backing owned
    /// cohort, but it cannot retain a borrow of the inbox or mutate the
    /// candidate.
    #[doc(hidden)]
    pub(crate) fn with_resident_receive_candidate_words<R>(
        &self,
        candidate: &ResidentReceiveCandidate,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let entry = self.validate_resident_receive_candidate(candidate)?;
        let InboxEntry::Message { term, token, .. } = entry else {
            unreachable!("a validated receive candidate remains a message")
        };
        Ok(lend(*term, token.live_trace_parts()))
    }

    /// Lend one exact fiber candidate only to the process-owned purpose
    /// terminal.
    ///
    /// The mailbox entry remains part of the complete process inventory
    /// throughout this higher-ranked call, and only the scalar coordinate
    /// survives it.
    pub(crate) fn with_resident_fiber_receive_candidate_words<R>(
        &self,
        candidate: &ResidentReceiveCandidate,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let entry = self.validate_resident_receive_candidate(candidate)?;
        let InboxEntry::Message { term, token, .. } = entry else {
            unreachable!("a validated fiber receive candidate remains a message")
        };
        Ok(lend(*term, token.live_trace_parts()))
    }

    /// Commit one prevalidated selected receive removal.
    ///
    /// The scheduler calls this only after trace publication has settled. The
    /// active task barrier excludes every competing mailbox mutation, so a
    /// validation failure is a framework invariant rather than a retryable
    /// state. Removal, cursor reset, packed accounting, and generation advance
    /// are allocation-free.
    #[doc(hidden)]
    pub fn commit_resident_receive_candidate(
        &mut self,
        candidate: ResidentReceiveCandidate,
    ) -> ResidentInboxMsgToken {
        self.validate_resident_receive_candidate(&candidate)
            .expect("a prevalidated selected receive candidate remains exact through commit");
        let removed = match candidate.lane {
            ResidentReceiveLane::Priority => {
                let removed = self
                    .priority_messages
                    .remove(candidate.index)
                    .expect("the prevalidated priority candidate remains installed");
                let InboxEntry::Message { token, .. } = &removed else {
                    unreachable!("the prevalidated priority candidate remains a message")
                };
                self.remove_message_counts(1, message_gc_root_count(token));
                removed
            }
            ResidentReceiveLane::Ordinary => self
                .entries
                .remove(candidate.index)
                .expect("the prevalidated ordinary candidate remains installed"),
        };
        if let InboxEntry::Message { token, .. } = &removed
            && matches!(candidate.lane, ResidentReceiveLane::Ordinary)
        {
            self.remove_message_counts(1, message_gc_root_count(token));
        }
        if matches!(candidate.lane, ResidentReceiveLane::Ordinary)
            && candidate.index < self.signal_floor
        {
            self.signal_floor -= 1;
        }
        self.bump_receive_generation()
            .expect("a prevalidated receive generation remains advanceable");
        self.priority_save_ptr = 0;
        self.save_ptr = 0;
        let InboxEntry::Message { token, .. } = removed else {
            unreachable!("the committed receive candidate remains a message")
        };
        token.into_seq_trace_token()
    }

    /// The current selective-receive save-pointer position (a physical index
    /// into the entry deque). Primarily for testing / diagnostics.
    pub fn save_ptr(&self) -> usize {
        self.save_ptr
    }

    /// Total number of entries (messages AND signals) currently in the unified
    /// arrival-ordered deque. Diagnostics only (alias_trace timeline capture).
    pub fn entry_count(&self) -> usize {
        self.entries.len() + self.priority_messages.len()
    }

    /// Monotone removal generation since this inbox was created. An independent
    /// mailbox-await snapshots this so a removal below its watermark forces a
    /// conservative full re-scan.
    pub fn removals(&self) -> u64 {
        self.removals
    }

    /// Advance the save pointer past the current candidate message.
    ///
    /// Called by `loop_rec_end` when the candidate did not match. The pointer
    /// moves to just past the current message (skipping any intervening signal
    /// entries), so the next `loop_rec` sees the following message.
    pub fn advance_save(&mut self) {
        if self.priority_save_ptr < self.priority_messages.len() {
            self.priority_save_ptr += 1;
            return;
        }
        self.save_ptr = match self.first_message_index_from(self.save_ptr) {
            Some(i) => i + 1,
            None => self.ordinary_receive_scan_end(self.save_ptr),
        };
    }

    /// Reset the save pointer to the head of the queue (post-timeout rescan).
    pub fn reset_save(&mut self) {
        {
            self.priority_save_ptr = 0;
        }
        self.save_ptr = 0;
    }

    /// Visit every resident message word and live sequential-trace label.
    ///
    /// Every visible or pending copied message contributes one payload slot;
    /// a live token contributes one additional label slot. Signals contribute their live
    /// execution roots. The callback is higher-ranked at the caller and no
    /// word reference can be retained beyond the enumeration.
    ///
    /// # Panics
    ///
    /// Panics if the packed root count has drifted from the complete entry
    /// traversal.
    #[doc(hidden)]
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(InboxRootKind, &'roots mut ExecutionWord),
    ) -> InboxFragmentRootAuthority {
        let mut expected_signal_roots = 0usize;
        self.resident_signal_root_counts(|_| {
            expected_signal_roots = expected_signal_roots
                .checked_add(1)
                .expect("resident signal root count overflowed");
        });
        let Self {
            seq_trace_generation,
            publication_identity,
            entries,
            same_owner_arrivals,
            priority_messages,
            save_ptr,
            priority_save_ptr,
            message_counts,
            signal_count,
            signal_floor,
            removals,
        } = self;
        let _: &mut Option<crate::SeqTraceResetGeneration> = seq_trace_generation;
        let _: &mut InboxPublicationIdentity = publication_identity;
        let _: &mut VecDeque<InboxEntry> = entries;
        let _: &mut VecDeque<InboxEntry> = priority_messages;
        let _: &mut usize = save_ptr;
        let _: &mut usize = priority_save_ptr;
        let _: &mut InboxMessageCounts = message_counts;
        let _: &mut usize = signal_count;
        let _: &mut usize = signal_floor;
        let _: &mut u64 = removals;
        let _: fn(&Signal) = Signal::assert_detached_root_contract;
        let mut visited_roots = 0usize;
        let mut pending_roots = 0usize;
        for slot in same_owner_arrivals {
            if let Some(payload) = &mut slot.payload {
                visit(InboxRootKind::Message, payload);
                visited_roots += 1;
                pending_roots += 1;
            }
        }
        for entry in priority_messages.iter_mut().chain(entries.iter_mut()) {
            match entry {
                InboxEntry::Message { term, token, .. } => {
                    visit(InboxRootKind::Message, term);
                    visited_roots += 1;
                    if let Some(label) = token.live_label_mut() {
                        visit(InboxRootKind::SeqTraceLabel, label);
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
        assert_eq!(
            message_counts
                .gc_root_count()
                .checked_add(expected_signal_roots)
                .and_then(|roots| roots.checked_add(pending_roots))
                .expect("resident inbox root count overflowed"),
            visited_roots,
            "resident inbox root census drifted from the complete execution-word visitor"
        );
        InboxFragmentRootAuthority { _private: () }
    }

    /// Whether a delivered selected monitor `DOWN` remains in either mailbox
    /// lane for this exact reference.
    pub(crate) fn has_delivered_monitor_down(&self, monitor_ref: &Ref) -> bool {
        self.priority_messages
            .iter()
            .chain(self.entries.iter())
            .any(|entry| {
                matches!(
                    entry,
                    InboxEntry::Message { token, .. }
                        if token.monitor_down_ref() == Some(monitor_ref)
                )
            })
    }

    /// Remove the first delivered selected monitor `DOWN` for one exact ref.
    ///
    /// Priority messages are searched first because they precede the ordinary
    /// lane in receive order. A successful removal rewinds both selective
    /// receive cursors and updates the packed message/root counts, priority
    /// population, signal floor, and removal generation without allocating.
    /// A wrong ref returns `false` without changing any inbox byte.
    pub(crate) fn remove_delivered_monitor_down(&mut self, monitor_ref: &Ref) -> bool {
        if let Some(index) = self.priority_messages.iter().position(|entry| {
            matches!(
                entry,
                InboxEntry::Message { token, .. }
                    if token.monitor_down_ref() == Some(monitor_ref)
            )
        }) {
            let removed = self
                .priority_messages
                .remove(index)
                .expect("the matching priority DOWN remains installed");
            let InboxEntry::Message { token, .. } = removed else {
                unreachable!("the matching priority DOWN remains a message")
            };
            self.remove_message_counts(1, message_gc_root_count(&token));
            self.bump_receive_generation()
                .expect("resident inbox receive generation exhausted");
            self.priority_save_ptr = 0;
            self.save_ptr = 0;
            return true;
        }

        let Some(index) = self.entries.iter().position(|entry| {
            matches!(
                entry,
                InboxEntry::Message { token, .. }
                    if token.monitor_down_ref() == Some(monitor_ref)
            )
        }) else {
            return false;
        };
        let removed = self.remove_entry(index);
        debug_assert!(matches!(removed, InboxEntry::Message { .. }));
        self.priority_save_ptr = 0;
        self.save_ptr = 0;
        true
    }

    /// Classify one complete selected mailbox for an allocation-free flush.
    ///
    /// The callback receives only message payload words. Signals are retained
    /// without inspection. Every decision and retained-entry seat is reserved
    /// before this method returns, so a later heap transaction can commit the
    /// exact rewrite without allocation or semantic projection.
    #[doc(hidden)]
    pub fn prepare_resident_message_flush<E>(
        &self,
        mut remove: impl FnMut(ExecutionWord) -> Result<bool, E>,
    ) -> Result<PreparedResidentMessageFlush, ResidentMessageFlushPreparationFailure<E>> {
        let mut priority_remove = Vec::new();
        priority_remove
            .try_reserve_exact(self.priority_messages.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;
        let mut ordinary_remove = Vec::new();
        ordinary_remove
            .try_reserve_exact(self.entries.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;
        let mut priority_kept = VecDeque::new();
        priority_kept
            .try_reserve_exact(self.priority_messages.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;
        let mut ordinary_kept = VecDeque::new();
        ordinary_kept
            .try_reserve_exact(self.entries.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;

        let mut removed = 0usize;
        for entry in &self.priority_messages {
            let decision = match entry {
                InboxEntry::Message { term, .. } => {
                    remove(*term).map_err(ResidentMessageFlushPreparationFailure::Classify)?
                }
                InboxEntry::Signal(_) => {
                    unreachable!("the selected priority lane contains only messages")
                }
            };
            removed += usize::from(decision);
            priority_remove.push(decision);
        }
        for entry in &self.entries {
            let decision = match entry {
                InboxEntry::Message { term, .. } => {
                    remove(*term).map_err(ResidentMessageFlushPreparationFailure::Classify)?
                }
                InboxEntry::Signal(_) => false,
            };
            removed += usize::from(decision);
            ordinary_remove.push(decision);
        }
        let removed = u64::try_from(removed)
            .map_err(|_| ResidentMessageFlushPreparationFailure::GenerationExhausted)?;
        let final_removals = self
            .removals
            .checked_add(removed)
            .ok_or(ResidentMessageFlushPreparationFailure::GenerationExhausted)?;
        Ok(PreparedResidentMessageFlush {
            priority_remove: priority_remove.into_boxed_slice(),
            ordinary_remove: ordinary_remove.into_boxed_slice(),
            priority_kept,
            ordinary_kept,
            final_removals,
        })
    }

    /// Commit one fully classified selected mailbox flush.
    ///
    /// No allocation, term read, or failure remains. Kept messages and every
    /// signal preserve their relative lane order, while all receive cursors
    /// restart at the queue head exactly as OTP's zero-time flush receive does.
    #[doc(hidden)]
    pub fn commit_resident_message_flush(
        &mut self,
        mut prepared: PreparedResidentMessageFlush,
    ) -> usize {
        assert_eq!(
            prepared.priority_remove.len(),
            self.priority_messages.len(),
            "a prepared priority flush retains the exact mailbox generation"
        );
        assert_eq!(
            prepared.ordinary_remove.len(),
            self.entries.len(),
            "a prepared ordinary flush retains the exact mailbox generation"
        );
        let mut removed = 0usize;
        for (entry, remove) in std::mem::take(&mut self.priority_messages)
            .into_iter()
            .zip(prepared.priority_remove)
        {
            if remove {
                let InboxEntry::Message { token, .. } = entry else {
                    unreachable!("the selected priority lane contains only messages")
                };
                self.remove_message_counts(1, message_gc_root_count(&token));
                removed += 1;
            } else {
                prepared.priority_kept.push_back(entry);
            }
        }

        let mut first_signal = None;
        for (entry, remove) in std::mem::take(&mut self.entries)
            .into_iter()
            .zip(prepared.ordinary_remove)
        {
            if remove {
                let InboxEntry::Message { token, .. } = entry else {
                    unreachable!("a selected flush never removes a signal")
                };
                self.remove_message_counts(1, message_gc_root_count(&token));
                removed += 1;
            } else {
                if matches!(entry, InboxEntry::Signal(_)) {
                    first_signal.get_or_insert(prepared.ordinary_kept.len());
                }
                prepared.ordinary_kept.push_back(entry);
            }
        }
        self.priority_messages = prepared.priority_kept;
        self.entries = prepared.ordinary_kept;
        self.priority_save_ptr = 0;
        self.save_ptr = 0;
        self.signal_floor = first_signal.unwrap_or(self.entries.len());
        self.removals = prepared.final_removals;
        removed
    }

    // -- token introspection (seq_trace) -----------------------------------

    // -- signal side --------------------------------------------------------

    /// Enqueue every signal in original arrival order, including direct kill.
    /// A kill prevents execution but cannot overtake earlier relationship
    /// effects from its sender. This method does not transform the signal's
    /// payload; the caller prepares it before enqueue.
    pub fn push_signal(&mut self, signal: Signal) {
        self.entries.push_back(InboxEntry::Signal(Box::new(signal)));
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

        if let InboxEntry::Message { token, .. } = &entry {
            self.remove_message_counts(1, message_gc_root_count(token));
        }
        // v0.8 A5: bump the removals counter so a live mailbox-await watermark
        // (a physical index this shift-adjust does NOT reach) knows to re-scan.

        self.bump_receive_generation()
            .expect("resident inbox receive generation exhausted");

        if i < self.save_ptr {
            self.save_ptr -= 1;
        }
        if i < self.signal_floor {
            self.signal_floor -= 1;
        }

        entry
    }

    /// Constant-time bound check for [`Self::signal_floor`]. The mixed mutation
    /// law reconciles the signal-free prefix. Rewalking that entire prefix on
    /// each scanner would make debug execution quadratic in mailbox size.
    #[inline]
    fn debug_assert_signal_floor(&self) {
        debug_assert!(
            self.signal_floor <= self.entries.len(),
            "signal_floor {} exceeds entries len {}",
            self.signal_floor,
            self.entries.len()
        );
    }

    /// Dequeue the first signal in arrival order. Returns `None` when no
    /// signal is pending.
    ///
    /// Removing the signal from its arrival slot preserves the relative order
    /// of the surrounding messages and remaining signals.
    pub fn next_signal(&mut self) -> Option<Signal> {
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
    /// Consume kill only when it is the next signal. Earlier relationship
    /// effects retain their arrival order. The ordinary removal adjusts the
    /// receive position; kill never converts to a mailbox message.
    pub fn pop_high_prio_signal(&mut self) -> Option<Signal> {
        if self.has_high_priority_signal() {
            self.next_signal()
        } else {
            None
        }
    }

    /// Whether the next queued signal is a direct kill.
    #[doc(hidden)]
    pub fn has_high_priority_signal(&self) -> bool {
        self.signal_iter().next().is_some_and(is_high_priority)
    }

    /// Whether a direct kill is queued anywhere in the original signal order.
    /// This vetoes bytecode and trap resumption, without granting permission to
    /// consume kill before earlier signal effects.
    #[doc(hidden)]
    pub fn has_pending_direct_kill(&self) -> bool {
        self.signal_iter().any(is_high_priority)
    }

    /// Whether the arrival-ordered signal lane retains selected system work.
    #[doc(hidden)]
    pub fn has_system_task_signal(&self) -> bool {
        self.signal_iter().any(|signal| {
            matches!(
                signal,
                Signal::SystemTask { .. } | Signal::InternalSystemTask { .. }
            )
        })
    }

    /// Remove the first arrival-ordered signal, returning its physical index
    /// and exact owned signal.
    ///
    /// This removal leaves the save pointer unchanged. The caller either
    /// restores that signal with [`Self::restore_signal_in_place`] or settles
    /// the removed slot with [`Self::discard_signal_slot`]. Term-bearing
    /// conversion uses the separate rooted resident signal-fold transaction.
    ///
    /// # Panics
    ///
    /// Never in practice: `i` is produced by scanning `self.entries` for a
    /// `Signal` entry immediately above, so the `remove` at `i` is always
    /// in-bounds and always yields `InboxEntry::Signal`.
    pub fn take_next_queued_signal(&mut self) -> Option<(usize, Signal)> {
        if self.signal_count == 0 {
            // No signal can be found in the arrival queue.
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
    /// A direct kill at the signal front makes
    /// this return false. The selected owner uses this immutable probe while
    /// the boxed request still occupies its exact arrival slot, then reserves
    /// every pending-holder destination before calling
    /// [`Self::take_next_selected_introspect_request`].
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_introspect_request(&self) -> bool {
        if self.has_high_priority_signal() || self.signal_count == 0 {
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

    /// Inspect only the original front signal before reserving its mutation.
    #[doc(hidden)]
    pub fn next_signal_process_flag_depth(&self) -> Option<Option<usize>> {
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(match signal.as_ref() {
                    Signal::ProcessFlagRequest { save_calls, .. } => Some(*save_calls),
                    _ => None,
                }),
                InboxEntry::Message { .. } => None,
            })
            .flatten()
    }

    /// Whether the next serviceable signal requires the actor's MAIN boundary.
    /// The request and its immutable source remain at the original arrival seat.
    #[doc(hidden)]
    pub fn next_signal_is_selected_trace_change(&self) -> bool {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return false;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => {
                    Some(matches!(&**signal, Signal::SelectedTraceChange { .. }))
                }
                InboxEntry::Message { .. } => None,
            })
            .unwrap_or(false)
    }

    fn next_selected_trace_change_mut(&mut self) -> Option<&mut crate::SelectedTraceChangeRequest> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        match self
            .entries
            .iter_mut()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(signal.as_mut()),
                InboxEntry::Message { .. } => None,
            })? {
            Signal::SelectedTraceChange { request } => Some(request),
            _ => None,
        }
    }

    /// Withdraw the exact original boxed trace request for final Port-home publication.
    /// No replacement box or arrival seat is allocated. The original physical
    /// slot is restored on ingress refusal or settled only after accepted transfer.
    ///
    /// # Panics
    /// Panics if the qualified front arrival is no longer a signal.
    #[doc(hidden)]
    pub fn take_selected_trace_change_home_source(&mut self) -> Option<(usize, Box<Signal>)> {
        if !self.next_signal_is_selected_trace_change() {
            return None;
        }
        let index = (self.signal_floor..self.entries.len())
            .find(|&index| matches!(self.entries[index], InboxEntry::Signal(_)))?;
        self.signal_floor = index;
        let InboxEntry::Signal(source) = self.entries.remove(index).expect("exact front arrival")
        else {
            unreachable!("qualified trace request is the original signal");
        };
        self.signal_count -= 1;
        Some((index, source))
    }

    /// Restore the same boxed request to its unchanged original arrival slot.
    ///
    /// # Panics
    /// Panics if the service releases the original slot's conserved capacity.
    #[doc(hidden)]
    pub fn restore_selected_trace_change_home_source(&mut self, index: usize, source: Box<Signal>) {
        assert!(matches!(&*source, Signal::SelectedTraceChange { .. }));
        assert!(
            self.entries.len() < self.entries.capacity(),
            "original arrival capacity remains admitted"
        );
        self.entries.insert(index, InboxEntry::Signal(source));
        self.signal_count += 1;
        self.signal_floor = self.signal_floor.min(index);
    }

    /// Settle the accepted original transfer with the normal receive generation law.
    ///
    /// # Panics
    /// Panics if the canonical receive generation is exhausted.
    #[doc(hidden)]
    pub fn commit_selected_trace_change_home_slot(&mut self, index: usize) {
        self.discard_signal_slot(index);
    }

    /// Withdraw only the front request's word-free probe for guard-free service.
    /// Its request, completion producer and arrival coordinate remain in place.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the exact transfer keeps request, code cohort and probe ownership separate"
    )]
    pub fn take_next_selected_trace_change_probe(
        &mut self,
    ) -> Option<(
        dreamvm_error::YieldingTrace4Request,
        Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
        Option<Box<crate::SelectedTraceChangeProbe>>,
    )> {
        let request = self.next_selected_trace_change_mut()?;
        Some((
            request.request.clone(),
            request.admission.clone(),
            request.probe.take(),
        ))
    }

    /// Restore one probe to the same arrival-positioned request after service.
    ///
    /// # Panics
    ///
    /// Panics if the owner replaces its front request or already owns a probe
    /// during a synchronous guard-free service invocation.
    #[doc(hidden)]
    pub fn restore_next_selected_trace_change_probe(
        &mut self,
        probe: Option<Box<crate::SelectedTraceChangeProbe>>,
    ) {
        let request = self
            .next_selected_trace_change_mut()
            .expect("the target service retains its exact trace-change front");
        assert!(request.probe.is_none(), "one request owns one probe");
        request.probe = probe;
    }

    /// Consume the preclassified request after every pending holder reserves.
    ///
    /// No allocation or user destructor occurs between removal and return.
    /// The vacated signal slot is settled before the move-only request leaves
    /// the inbox, preserving the receive save pointer and message cutoff.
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
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_internal_system_task(&self) -> bool {
        if self.has_high_priority_signal() || self.signal_count == 0 {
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

    /// Describe the next selected incoming-monitor storage requirement.
    ///
    /// The signal remains in its exact arrival slot while the process reserves
    /// cold target-side monitor state. A direct kill at the front keeps precedence and
    /// therefore makes this probe return `None`.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_monitor_has_registered_name(&self) -> Option<bool> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(match &**signal {
                    Signal::Monitor {
                        registered_name, ..
                    } => Some(registered_name.is_some()),
                    _ => None,
                }),
                InboxEntry::Message { .. } => None,
            })
            .flatten()
    }

    /// Snapshot the next link identity and inherited sessions without consuming it.
    #[doc(hidden)]
    pub fn next_signal_selected_link_source(
        &self,
    ) -> Result<
        Option<(
            dreamvm_term::Pid,
            Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
        )>,
        dreamvm_trace::registry::SelectedTraceePublicationRejection,
    > {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return Ok(None);
        }
        let signal = self
            .entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(&**signal),
                InboxEntry::Message { .. } => None,
            });
        match signal {
            Some(Signal::Link {
                from,
                trace_inheritance,
            }) => Ok(Some((
                from.clone(),
                trace_inheritance
                    .as_ref()
                    .map(dreamvm_trace::registry::SelectedLinkTraceInheritance::try_clone)
                    .transpose()?,
            ))),
            _ => Ok(None),
        }
    }

    /// Snapshot an unlink's exact acknowledgement identity before mutation.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_unlink_source(&self) -> Option<(dreamvm_term::Pid, u64)> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(match &**signal {
                    Signal::Unlink { from, id } => Some((from.clone(), *id)),
                    _ => None,
                }),
                InboxEntry::Message { .. } => None,
            })
            .flatten()
    }

    /// Whether the next ordinary signal needs the selected owner signal fold.
    ///
    /// The signal stays in place. A direct kill remains ahead of this lane and
    /// therefore prevents admission until the owner has applied it.
    #[must_use]
    pub(crate) fn next_signal_is_resident_fold_candidate(&self) -> bool {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return false;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(matches!(
                    &**signal,
                    Signal::Exit { .. }
                        | Signal::PortExit { .. }
                        | Signal::Down { .. }
                        | Signal::TimeOffsetChange { .. }
                        | Signal::AliasMsg { .. }
                        | Signal::ProcessSuspensionRequest { .. }
                )),
                InboxEntry::Message { .. } => None,
            })
            .unwrap_or(false)
    }

    /// Return the generation of the next ordinary signal-fold placeholder.
    pub(crate) fn next_resident_signal_fold_placeholder(&self) -> Option<core::num::NonZeroU64> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => match signal.as_ref() {
                    Signal::ResidentSignalFold { generation } => Some(Some(*generation)),
                    _ => Some(None),
                },
                InboxEntry::Message { .. } => None,
            })
            .flatten()
    }

    /// Move the next preclassified signal into its process-owned holder.
    ///
    /// The rootless marker replaces the signal inside the existing box, so
    /// this transfer allocates nothing and leaves all queue counters and
    /// physical positions unchanged.
    pub(crate) fn install_resident_signal_fold_placeholder(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<Signal> {
        if !self.next_signal_is_resident_fold_candidate() {
            return None;
        }
        let signal = self
            .entries
            .iter_mut()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(signal),
                InboxEntry::Message { .. } => None,
            })
            .expect("the immutable fold probe retains the first ordinary signal");
        Some(std::mem::replace(
            signal.as_mut(),
            Signal::ResidentSignalFold { generation },
        ))
    }

    /// Restore one cancelled signal fold at its exact arrival position.
    #[allow(
        clippy::result_large_err,
        reason = "a stale placeholder returns the original signal for caller-controlled retirement"
    )]
    pub(crate) fn restore_resident_signal_fold_placeholder(
        &mut self,
        generation: core::num::NonZeroU64,
        signal: Signal,
    ) -> Result<(), Signal> {
        #[cfg(not(feature = "signal-fold-floor"))]
        let mut entries = self.entries.iter_mut();
        #[cfg(feature = "signal-fold-floor")]
        let mut entries = self.entries.iter_mut().skip(self.signal_floor);
        let Some(slot) = entries.find_map(|entry| match entry {
            InboxEntry::Signal(slot)
                if matches!(
                    slot.as_ref(),
                    Signal::ResidentSignalFold {
                        generation: installed
                    } if *installed == generation
                ) =>
            {
                Some(slot)
            }
            InboxEntry::Signal(_) | InboxEntry::Message { .. } => None,
        }) else {
            return Err(signal);
        };
        let placeholder = std::mem::replace(slot.as_mut(), signal);
        assert!(matches!(
            placeholder,
            Signal::ResidentSignalFold {
                generation: installed
            } if installed == generation
        ));
        Ok(())
    }

    /// Consume the preclassified internal task after holder reservation.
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
        if self.has_high_priority_signal() || self.signal_count == 0 {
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
    /// condition exactly. Settlement also invalidates independent receive
    /// coordinates, just like an ordinary entry removal.
    ///
    /// # Panics
    ///
    /// Panics if the canonical receive generation is exhausted.
    pub fn discard_signal_slot(&mut self, index: usize) {
        self.bump_receive_generation()
            .expect("resident inbox receive generation exhausted");
        if index < self.save_ptr {
            self.save_ptr -= 1;
        }
    }

    /// Whether any signal is pending (either queue).
    pub fn signal_is_empty(&self) -> bool {
        debug_assert!(self.signal_count <= self.entries.len());
        self.signal_count == 0
    }

    /// Total number of pending signals across both queues.
    pub fn signal_len(&self) -> usize {
        debug_assert!(self.signal_count <= self.entries.len());
        self.signal_count
    }

    /// Signals visible in this process's resident inbox.
    ///
    /// The default profile also includes its producer staging buffer. Selected
    /// callers which need accepted but not yet folded arrivals must combine
    /// this value with the process's arrival-owner claim under its exact lease.
    pub fn pending_signal_len(&self) -> usize {
        self.signal_count
    }

    /// O(n) ground-truth signal count over the arrival queue, the definition
    /// `signal_count` mirrors. Used by the mixed mutation reconciliation law,
    /// rather than rewalking the mailbox on each debug readiness query.
    #[cfg(test)]
    fn scan_signal_len(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, InboxEntry::Signal(_)))
            .count()
    }

    /// Iterate signals in original arrival order. Read-only; does not consume.
    pub fn signal_iter(&self) -> impl Iterator<Item = &Signal> {
        let entries = self.entries.iter();
        entries
            .skip(if self.signal_count == 0 {
                self.entries.len()
            } else {
                self.signal_floor
            })
            .filter_map(|e| match e {
                InboxEntry::Signal(s) => Some(&**s),
                InboxEntry::Message { .. } => None,
            })
    }

    // These readiness predicates reject an empty signal set before examining
    // exit semantics. The shared iterator also skips that empty set and the
    // established signal-free prefix for root census and other signal readers.
    // With signals present it filters the remaining arrival-ordered suffix;
    // messages interleaved among those signals remain part of that walk.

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
    /// Scheduler callers use this only after the selected arrival-owner claim
    /// has been folded by its resident `Action`. The scan therefore observes
    /// the same FIFO that the parked signal fold will consume.
    pub fn has_pending_process_liveness_barrier(&self) -> bool {
        self.signal_count != 0
            && self.signal_iter().any(|signal| {
                matches!(
                    signal,
                    Signal::GroupLeaderRequest { .. }
                        | Signal::ProcessBooleanQuery { .. }
                        | Signal::ProcessFlagRequest { .. }
                        | Signal::ResetSeqTrace { .. }
                        | Signal::NativeInfoRequest { .. }
                ) || matches!(
                    signal,
                    Signal::ProcessLivenessReply { .. }
                        | Signal::NativeInfoReply { .. }
                        | Signal::ProcessSuspensionReply { .. }
                )
            })
    }

    /// Whether the ingested FIFO owes a primitive Port owner grant.
    ///
    /// A process awaiting its own Port call must still serve this grant.
    /// Scheduler service consumes the original FIFO, including older signals,
    /// without resuming the parked interpreter or bypassing arrival order.
    #[doc(hidden)]
    pub fn has_pending_primitive_port_connect_grant(&self) -> bool {
        self.signal_count != 0
            && self
                .signal_iter()
                .any(|signal| matches!(signal, Signal::PrimitivePortConnectGrant { .. }))
    }

    /// Take only the ordinary reply for one retained hard-load wait.
    /// Fatal and unrelated signals keep their exact relative arrival order.
    pub(crate) fn take_hard_load_liveness_reply(
        &mut self,
        wait: &dreamvm_resources::ProcessLivenessWait,
    ) -> Option<dreamvm_resources::ProcessLivenessReplyFence> {
        let index = self
            .entries
            .iter()
            .enumerate()
            .find_map(|(index, entry)| match entry {
                InboxEntry::Signal(signal) => match &**signal {
                    Signal::ProcessLivenessReply { fence } if fence.matches_wait(wait) => {
                        Some(index)
                    }
                    _ => None,
                },
                InboxEntry::Message { .. } => None,
            })?;
        let InboxEntry::Signal(signal) = self.remove_entry(index) else {
            unreachable!("a matching liveness reply retains its signal slot");
        };
        self.signal_count -= 1;
        let Signal::ProcessLivenessReply { fence } = *signal else {
            unreachable!("the selected reply retains its exact wait identity");
        };
        self.debug_assert_signal_floor();
        Some(fence)
    }

    pub(crate) fn has_retained_load_code_check(
        &self,
        module: &erly_symbols::Atom,
        coordinator: &dreamvm_term::Pid,
    ) -> bool {
        self.signal_iter().any(|signal| {
            matches!(signal,
            Signal::InternalSystemTask {
                kind: SystemTaskKind::CheckProcessCode { module: requested },
                reply,
            } if requested.atom() == module && reply.destination_pid() == coordinator)
        })
    }

    /// Select only the internal CPC reply owed to a retained load coordinator.
    /// Fatal and relationship signals retain their original relative order.
    pub(crate) fn take_retained_load_code_check(
        &mut self,
        module: &erly_symbols::Atom,
        coordinator: &dreamvm_term::Pid,
    ) -> Option<crate::PreparedResidentSignalDelivery> {
        let index = self.entries.iter().position(|entry| match entry {
            InboxEntry::Signal(signal) => matches!(&**signal,
                Signal::InternalSystemTask {
                    kind: SystemTaskKind::CheckProcessCode { module: requested },
                    reply,
                } if requested.atom() == module && reply.destination_pid() == coordinator),
            InboxEntry::Message { .. } => false,
        })?;
        let InboxEntry::Signal(signal) = self.remove_entry(index) else {
            unreachable!("the retained control request keeps its original slot");
        };
        self.signal_count -= 1;
        let Signal::InternalSystemTask { reply, .. } = *signal else {
            unreachable!("the retained control request keeps its original kind");
        };
        self.debug_assert_signal_floor();
        Some(reply)
    }

    /// Remove the terminal DOWN or all queued persistent CHANGE signals for
    /// this reference. Published messages use the original loaded flush loop.
    pub fn flush_down_signal(&mut self, target_ref: &Ref) {
        self.debug_assert_signal_floor();
        let mut index = self.signal_floor;
        while index < self.entries.len() {
            let (matches, persistent) = match &self.entries[index] {
                InboxEntry::Signal(signal) => match &**signal {
                    Signal::Down { ref_id, .. } => (ref_id == target_ref, false),
                    Signal::TimeOffsetChange { ref_id, .. } => (ref_id == target_ref, true),
                    _ => (false, false),
                },
                InboxEntry::Message { .. } => (false, false),
            };
            if matches {
                self.remove_entry(index);
                self.signal_count -= 1;
                if !persistent {
                    break;
                }
            } else {
                index += 1;
            }
        }
        self.debug_assert_signal_floor();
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

impl Inbox {
    pub(crate) fn prepare_selected_guarded_staged_publication<'drain>(
        &mut self,
        placeholder: ExecutionWord,
        mut front: GuardedResidentStagedFront<'drain>,
    ) -> ResidentStagedFrontPreparation<'drain> {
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

    pub(crate) fn prepare_selected_rootless_staged_publication<'drain>(
        &mut self,
        front: GuardedResidentStagedFront<'drain>,
    ) -> ResidentRootlessStagedFrontPreparation<'drain> {
        self.prepare_selected_rootless_staged_publication_with(front, |_| {})
    }

    fn prepare_selected_rootless_staged_publication_with<'drain>(
        &mut self,
        mut front: GuardedResidentStagedFront<'drain>,
        before_validate: impl FnOnce(&mut Self),
    ) -> ResidentRootlessStagedFrontPreparation<'drain> {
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
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(after_signal_count) else {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        };
        let credit = ResidentSignalPublicationCredit {
            reservation: reservation.seal(snapshot),
            after_signal_count,
            final_state,
        };
        before_validate(self);
        let credit_valid = credit.reservation.validate(
            self,
            credit.final_state,
            credit
                .reservation
                .rollback
                .and_then(|rollback| rollback.snapshot.after_signal(credit.after_signal_count)),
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

#[cfg(test)]
mod migration_tests {
    use super::*;
    use crate::live_set::PublicationPhase;

    #[test]
    fn same_owner_arrival_preparation_retains_invisible_roots_and_rejects_stale_slots() {
        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (first, first_batch) = inbox
            .prepare_same_owner_arrival(proof.nil(), false, from.clone())
            .expect("the original root slot and queue batch preadmit together");
        assert_eq!(inbox.message_len(), 0);
        assert_eq!(inbox.resident_root_counts(), (1, 0));
        let mut roots = 0;
        inbox
            .visit_roots_mut(|kind, word| {
                assert_eq!(kind, InboxRootKind::Message);
                assert_eq!(*word, proof.nil());
                roots += 1;
            })
            .retain();
        assert_eq!(roots, 1);
        assert!(inbox.prepare_same_owner_arrival_install(&first).is_some());
        assert!(inbox.cancel_same_owner_arrival(&first));
        assert_eq!(inbox.resident_root_counts(), (0, 0));
        drop(first_batch);

        let (next, next_batch) = inbox
            .prepare_same_owner_arrival(proof.nil(), false, from.clone())
            .expect("the original vacant slot can be reused");
        assert_eq!(first.slot, next.slot);
        assert_ne!(first.generation, next.generation);
        assert!(inbox.prepare_same_owner_arrival_install(&first).is_none());
        assert!(!inbox.cancel_same_owner_arrival(&first));

        let mut foreign = Inbox::new();
        let (foreign_first, foreign_first_batch) = foreign
            .prepare_same_owner_arrival(proof.nil(), false, from.clone())
            .expect("another Inbox admits its own root slot");
        assert!(foreign.cancel_same_owner_arrival(&foreign_first));
        drop(foreign_first_batch);
        let (foreign_id, foreign_batch) = foreign
            .prepare_same_owner_arrival(proof.nil(), false, from)
            .expect("the foreign Inbox reuses its own root slot");
        assert_eq!(next.slot, foreign_id.slot);
        assert_eq!(next.generation, foreign_id.generation);
        assert!(foreign.prepare_same_owner_arrival_install(&next).is_none());
        assert!(!foreign.cancel_same_owner_arrival(&next));
        assert!(
            inbox
                .prepare_same_owner_arrival_install(&foreign_id)
                .is_none()
        );
        assert!(inbox.cancel_same_owner_arrival(&next));
        assert!(foreign.cancel_same_owner_arrival(&foreign_id));
        drop((next_batch, foreign_batch));
    }

    #[test]
    fn owner_local_same_owner_arrival_prepares_its_final_fifo_batch_first() {
        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (arrival, mut batch) = inbox
            .prepare_owner_local_same_owner_arrival(proof.nil(), true, from)
            .expect("the queue slot and final owner-local batch are admitted together");

        assert_eq!(inbox.message_len(), 0);
        assert_eq!(inbox.resident_root_counts(), (1, 0));
        assert_eq!(batch.batch.len(), 1);
        assert_eq!(
            (
                batch.messages,
                batch.signals,
                batch.high_priority_signals,
                batch.system_task_requests,
            ),
            (1, 0, 0, 0)
        );
        let StagedEntry::ResidentMessage(message) = batch
            .batch
            .pop_prepared()
            .expect("the final FIFO batch retains its one message")
        else {
            panic!("the owner-local FIFO batch contains a user message");
        };
        assert!(batch.batch.is_empty());
        assert!(matches!(
            message.source,
            ResidentStagedMessageSource::SameOwner(ref queued)
                if queued.slot == arrival.slot
                    && queued.generation == arrival.generation
                    && std::sync::Weak::ptr_eq(&queued.inbox, &arrival.inbox)
        ));
        assert!(matches!(message.token, ResidentStagedSeqTrace::Reset));
        assert!(message.priority);
        assert!(inbox.cancel_same_owner_arrival(&arrival));
        assert_eq!(inbox.resident_root_counts(), (0, 0));
    }

    #[test]
    fn selected_system_payload_preserves_the_destination_sequence_token() {
        let message = ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("sigterm")),
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        )
        .expect("one selected system payload reserves its exact role");

        assert!(matches!(message.token, ResidentStagedSeqTrace::Preserve));
        assert!(
            matches!(message.source, ResidentStagedMessageSource::Owned(ref roles) if roles.len() == 1)
        );
        assert!(!message.priority);
    }

    fn owned_cohort(terms: Vec<OwnedTerm>) -> OwnedTermCohort {
        let mut storage =
            OwnedTermCohort::reserve_exact_storage(terms.len()).expect("fixture cohort storage");
        storage.extend(terms);
        OwnedTermCohort::from_preallocated(storage).expect("fixture roles share portable backing")
    }

    fn trace_metadata() -> ResidentSeqTraceMetadata {
        ResidentSeqTraceMetadata {
            generation: None,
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
        Signal::link(from)
    }

    fn arrival_route_fixture() -> (
        Arc<crate::PidDirectory>,
        Arc<ArrivalIngress>,
        crate::ResolvedPidRoute,
    ) {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let directory = crate::PidDirectory::new(domain, Arc::new(crate::PidGenerator::new()), 1);
        directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("one fixture PID");
        let target = reservation.pid().clone();
        reservation
            .prepare_publication(Some(0), PublicationPhase::Active)
            .expect("one routed fixture publication");
        reservation.publish();
        let route = directory
            .resolve_route(&target)
            .expect("the active fixture route resolves");
        let ingress = route
            .open_arrival_ingress()
            .expect("the exact fixture route opens one ingress");
        (directory, ingress, route)
    }

    fn owner_local_identity_batch(from: dreamvm_term::Pid) -> PreparedOwnerLocalArrivalBatch {
        let prepared = PreparedResidentSignalBatch::try_identity(link_signal(from))
            .expect("one owner-local identity signal prepares");
        let high_priority = usize::from(prepared.is_high_priority());
        let system_task = usize::from(prepared.is_system_task_request());
        let batch = prepared
            .try_into_batch()
            .unwrap_or_else(|_| panic!("one prepared local signal retains its exact slot"));
        PreparedOwnerLocalArrivalBatch::from_batch(batch, 0, 1, high_priority, system_task)
    }

    #[test]
    fn owner_local_arrival_revalidates_target_and_coalesces_fifo_batches() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = domain.mint_pid(61, 0).expect("target fixture pid");
        let stale_target = domain.mint_pid(62, 0).expect("stale target fixture pid");
        let first = domain.mint_pid(63, 0).expect("first source fixture pid");
        let second = domain.mint_pid(64, 0).expect("second source fixture pid");

        let first_batch = owner_local_identity_batch(first.clone());
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
        let first_batch = match ArrivalOwnerClaim::new_owner_local(target.clone(), first_batch) {
            Err(batch) => batch,
            Ok(_) => panic!("claim storage refusal must return the original unaccepted batch"),
        };
        assert!(
            !FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(std::cell::Cell::get),
            "the single reservation refusal was consumed"
        );
        let mut owner = ArrivalOwnerClaim::new_owner_local(target.clone(), first_batch)
            .unwrap_or_else(|_| panic!("retry admits the same original owner-local batch"));
        assert_eq!(
            (owner.pending_message_len(), owner.pending_signal_len()),
            (0, 1)
        );
        owner.inspect_state(|state| {
            assert_eq!((state.accepted, state.observed, state.signals), (1, 0, 1));
            assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(1)));
        });

        let second_batch = owner
            .append_owner_local(&stale_target, owner_local_identity_batch(second.clone()))
            .expect_err("a stale target cannot mutate the local holder");
        owner.inspect_state(|state| {
            assert_eq!((state.accepted, state.observed, state.signals), (1, 0, 1));
        });
        if owner.append_owner_local(&target, second_batch).is_err() {
            panic!("the exact target coalesces behind the first batch");
        }
        assert_eq!(
            (owner.pending_message_len(), owner.pending_signal_len()),
            (0, 2)
        );

        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        for expected in [first, second] {
            let mut front = drain
                .claim_front()
                .expect("the next local FIFO front remains");
            let entry = front
                .entry
                .take()
                .expect("the local front retains its source");
            assert_eq!(staged_identity_pid(entry), expected);
            front.commit();
        }
        assert!(drain.claim_front().is_none());
    }

    #[test]
    fn owner_transfer_preserves_posted_notice_and_fifo_during_movement() {
        let (directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(81, 0).unwrap();
        let second = domain.mint_pid(82, 0).unwrap();
        let wake = ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(first.clone())).unwrap(),
            )
            .unwrap_or_else(|_| panic!("open ingress"))
            .commit()
            .unwrap();
        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
            )
            .unwrap();
        let fence = ingress.prepare_owner_transfer(None).unwrap();
        let (refusal, fence) = match directory.begin_owner_migration(route.clone(), 0, fence) {
            Err(refusal) => refusal,
            Ok(_) => panic!("same-home refusal returns the unchanged source fence"),
        };
        assert_eq!(refusal, crate::PidMigrationError::SameDestination);
        let mut migration = directory
            .begin_owner_migration(route.clone(), 1, fence)
            .unwrap_or_else(|_| panic!("exact fenced source"));
        let notice = notice
            .into_owner_claim_recover()
            .err()
            .expect("movement returns the original posted notice");
        assert!(
            ingress
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(second.clone())).unwrap(),
                )
                .unwrap_or_else(|_| panic!("producers remain admitted while moving"))
                .commit()
                .is_none()
        );
        migration.prepare_activation().unwrap().publish();
        migration.finish_arrival_transfer(None).unwrap();
        let current = directory.resolve_route(route.key().pid()).unwrap();
        let notice = notice
            .restamp(current)
            .unwrap_or_else(|_| panic!("same canonical ingress"));
        let owner = notice
            .into_owner_claim_recover()
            .unwrap_or_else(|_| panic!("published owner"));
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        for expected in [first, second] {
            let mut front = drain.claim_front().unwrap();
            let Signal::Link { from, .. } = front.take_rootless_identity_after_prevalidation()
            else {
                panic!("original link source");
            };
            assert_eq!(from, expected);
            front.commit();
        }
        assert!(drain.claim_front().is_none());
        let state = ingress.staged.lock().unwrap();
        assert_eq!(
            (state.accepted, state.observed, state.retained_len()),
            (2, 2, 0)
        );
    }

    #[test]
    fn owner_transfer_requires_exact_claim_and_restamps_source_rollback() {
        let (directory, ingress, route) = arrival_route_fixture();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(83, 0)
            .unwrap();
        let wake = ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(from)).unwrap(),
            )
            .unwrap_or_else(|_| panic!("open ingress"))
            .commit()
            .unwrap();
        let mut owner: ArrivalOwnerClaim = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .unwrap()
            .into();
        assert!(ingress.prepare_owner_transfer(None).is_err());
        let fence = ingress.prepare_owner_transfer(Some(&owner)).unwrap();
        let mut migration = directory
            .begin_owner_migration(route.clone(), 1, fence)
            .unwrap_or_else(|_| panic!("exact fenced owner"));
        migration.prepare_source_restoration().unwrap().publish();
        assert!(migration.finish_arrival_transfer(None).is_err());
        migration.finish_arrival_transfer(Some(&mut owner)).unwrap();
        let ArrivalOwnerClaimKind::Routed(held) = owner.storage.0[0].as_ref().unwrap() else {
            panic!("retained routed owner");
        };
        assert_eq!(held.route.key().route_epoch(), migration.epoch());
        assert_eq!(held.action.route, held.route);
        let state = ingress.staged.lock().unwrap();
        assert_eq!(
            (state.accepted, state.observed, state.retained_len()),
            (1, 0, 1)
        );
        assert!(!state.owner_transfer);
    }

    #[test]
    fn arrival_ingress_claim_notice_and_owner_drain_conserve_fifo_frontiers() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(41, 0).expect("first fixture pid");
        let second = domain.mint_pid(42, 0).expect("second fixture pid");

        let first_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(first.clone()))
                .expect("the first identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the open ingress admits the first signal"),
        };
        let wake = first_commit
            .commit()
            .expect("the quiet ingress mints one wake claim");
        let second_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(second.clone()))
                .expect("the second identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the nonquiet ingress admits the second signal"),
        };
        assert!(
            second_commit.commit().is_none(),
            "one nonquiet generation publishes only one wake"
        );
        {
            let state = ingress
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!((state.accepted, state.observed), (2, 0));
            assert_eq!((state.signals, state.retained_len()), (2, 2));
            assert!(matches!(state.wake, ArrivalWakeState::Claimed(1)));
        }

        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .expect("the exact route accepts its sole wake notice");
        let owner = notice
            .into_owner_claim()
            .expect("the posted generation becomes one owner claim");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        for expected in [first, second] {
            let mut front = drain.claim_front().expect("the next FIFO signal remains");
            let Signal::Link { from, .. } = front.take_rootless_identity_after_prevalidation()
            else {
                panic!("the fixture retains one identity link")
            };
            assert_eq!(from, expected);
            front.commit();
        }
        assert!(drain.claim_front().is_none());
        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (2, 2));
        assert_eq!((state.signals, state.retained_len()), (0, 0));
        assert!(matches!(state.wake, ArrivalWakeState::Quiet(1)));
        drop(state);

        // An owner may observe this empty frontier and skip idle service.
        // A later remote publisher must still post a fresh wake generation.
        let late = domain.mint_pid(43, 0).expect("late fixture pid");
        let producer = Arc::clone(&ingress);
        let signal = late.clone();
        let wake = std::thread::spawn(move || {
            producer
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(signal)).unwrap(),
                )
                .unwrap_or_else(|_| panic!("the quiet ingress remains open"))
                .commit()
                .expect("late publication rearms the quiet owner")
        })
        .join()
        .expect("remote signal producer completes");
        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
            )
            .expect("the later exact route posts its wake");
        let mut drain =
            ArrivalIngress::begin_guarded_resident_drain(notice.into_owner_claim().unwrap());
        let mut front = drain.claim_front().expect("late work remains owned");
        assert!(matches!(front.take_rootless_identity_after_prevalidation(),
            Signal::Link { from, .. } if from == late));
        front.commit();
        assert!(drain.claim_front().is_none());
        let state = ingress.staged.lock().unwrap();
        assert_eq!((state.accepted, state.observed), (3, 3));
        assert!(matches!(state.wake, ArrivalWakeState::Quiet(2)));
    }

    #[test]
    fn arrival_ingress_retry_drop_and_close_retire_exact_sources() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(43, 0).expect("first fixture pid");
        let second = domain.mint_pid(44, 0).expect("second fixture pid");

        let first_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(first))
                .expect("the first identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the first signal is admitted"),
        };
        let wake = first_commit
            .commit()
            .expect("the first signal mints one wake claim");
        let second_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(second))
                .expect("the second identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the second signal is admitted"),
        };
        assert!(second_commit.commit().is_none());
        let owner = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .expect("the local route claims the ingress");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        drop(
            drain
                .claim_front()
                .expect("the first FIFO front is borrowed"),
        );
        let mut owner = drain.into_owner_claim();
        {
            let state = ingress
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!((state.accepted, state.observed, state.borrowed), (2, 0, 0));
            assert_eq!(state.retained_len(), 2);
            assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(1)));
        }

        owner.seal_admission();
        let late = domain.mint_pid(45, 0).expect("late fixture pid");
        assert!(
            ingress
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(late))
                        .expect("the late identity signal prepares"),
                )
                .is_err(),
            "sealed admission returns the exact late source"
        );
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let retired = drain
            .claim_front()
            .expect("the restored first front remains exact")
            .seal_admission_and_retire();
        assert_eq!(retired.len(), 2);
        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (2, 2));
        assert_eq!(state.retained_len(), 0);
        assert!(matches!(state.wake, ArrivalWakeState::Terminal(1)));
    }

    #[test]
    fn dropping_an_unconsumed_arrival_notice_terminally_retires_its_batch() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let source = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(46, 0)
            .expect("fixture pid");
        let commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(source))
                .expect("the identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the open ingress admits one signal"),
        };
        let wake = commit
            .commit()
            .expect("the quiet ingress mints one wake claim");
        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .expect("the exact route accepts its notice");
        drop(notice);

        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (1, 1));
        assert_eq!(state.retained_len(), 0);
        assert!(matches!(state.wake, ArrivalWakeState::Terminal(1)));
    }

    #[test]
    fn arrival_ingress_rootless_publication_preserves_relationship_and_liveness_order() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let linked = domain.mint_pid(47, 0).expect("fixture link pid");
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let batches = [
            PreparedResidentSignalBatch::try_identity(link_signal(linked.clone()))
                .expect("the relationship signal prepares"),
            PreparedResidentSignalBatch::try_identity(Signal::ProcessLivenessReply {
                fence: ack.into_reply_fence(),
            })
            .expect("the liveness reply prepares"),
        ];
        let mut wake = None;
        for batch in batches {
            let commit = match ingress.begin_prepared_resident_signal_commit(batch) {
                Ok(commit) => commit,
                Err(_) => panic!("the open ingress admits the prepared signal"),
            };
            let claim = commit.commit();
            assert!(
                wake.is_none() || claim.is_none(),
                "one nonquiet ingress generation has one wake claim"
            );
            wake = wake.or(claim);
        }
        let owner = wake
            .expect("the first admission mints one wake claim")
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .expect("the exact local route claims the batch");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let mut inbox = Inbox::new();
        while let Some(front) = drain.claim_front() {
            let prepared = inbox.prepare_selected_rootless_staged_publication(front);
            let ResidentRootlessStagedFrontPreparation::Prepared(publication) = prepared else {
                panic!("both fixture signals are rootless identity publications")
            };
            if publication.publish_into(&mut inbox).is_err() {
                panic!("the reserved rootless publication commits")
            }
        }

        let Some(Signal::Link { from, .. }) = inbox.next_signal() else {
            panic!("the relationship signal retains the first FIFO position")
        };
        assert_eq!(from, linked);
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);
        let Some(Signal::ProcessLivenessReply { mut fence }) = inbox.next_signal() else {
            panic!("the liveness barrier retains the second FIFO position")
        };
        fence.mark_alive();
        fence.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
    }

    #[test]
    fn arrival_ingress_message_and_trace_carriers_retain_one_fifo_generation() {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let tracee = domain.mint_pid(48, 0).expect("fixture tracee");
        let gc = SystemTaskKind::GarbageCollect {
            mode: crate::GcRequest::Major,
        };
        let reply = ingress
            .begin_prepared_system_task_reply_commit(system_task_reply_batch(
                "arrival_request",
                &gc,
                true,
            ))
            .expect("the open ingress admits the reply");
        let wake = reply
            .commit()
            .expect("the first message mints one wake claim");
        let trace = ingress
            .begin_prepared_exit_trace_commit(exit_trace_batch(
                "arrival_reason",
                tracee.clone(),
                TraceTimestampSnapshot::Monotonic(49),
            ))
            .expect("the nonquiet ingress admits the trace");
        assert!(trace.commit().is_none());

        let owner = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .expect("the exact local route claims the carrier batch");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let mut front = drain.claim_front().expect("the reply is first");
        let reply = front.entry.take().expect("the front retains its reply");
        front.commit();
        assert_eq!(
            system_task_reply_parts(reply),
            (
                "garbage_collect".to_owned(),
                "arrival_request".to_owned(),
                true,
            )
        );
        let mut front = drain.claim_front().expect("the exit trace is second");
        let trace = front.entry.take().expect("the front retains its trace");
        front.commit();
        assert_eq!(
            exit_trace_parts(trace),
            (
                "arrival_reason".to_owned(),
                tracee,
                TraceTimestampSnapshot::Monotonic(49),
            )
        );
        assert!(drain.claim_front().is_none());
    }

    fn staged_identity_pid(entry: StagedEntry) -> dreamvm_term::Pid {
        let StagedEntry::Signal(signal) = entry else {
            panic!("the fixture stages only identity signals")
        };
        let ResidentStagedSignal::Identity(Signal::Link { from, .. }) =
            signal.into_resident_signal()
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

    #[test]
    fn selected_alias_exit_is_direct_and_retains_qualified_priority() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(50, 0).expect("source fixture pid");
        let alias = domain.mint_ref([51, 0, 0]).expect("fixture alias");
        let recipe = ResidentSignalPublicationRecipe::selected_inbound_dist_alias_exit(
            source,
            alias.clone(),
            SelectedInboundDistExitReasonKind::Normal,
            Vec::new(),
            None,
            true,
        )
        .expect("a scalar alias exit has no resident roots");

        let ResidentSignalRecipeKind::Exit {
            link_exit,
            priority,
            normal_kills,
            origin,
            ..
        } = recipe.kind
        else {
            panic!("the purpose constructor must bind one exit recipe")
        };
        assert_eq!(
            origin,
            ResidentSignalExitOrigin::ValidatedInboundAlias(alias)
        );
        assert!(!link_exit, "an ALTACT alias exit is direct");
        assert!(priority, "the qualified EEP-76 bit is retained");
        assert!(!normal_kills, "a remote direct exit is not self-exit");
    }

    #[test]
    fn alias_kill_keeps_its_receiver_qualification_in_the_ordered_lane() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(52, 0).expect("source fixture");
        let alias = domain.mint_ref([53, 0, 0]).expect("alias fixture");
        let recipe = ResidentSignalPublicationRecipe::selected_local_alias_exit(
            source.clone(),
            alias.clone(),
            SelectedInboundDistExitReasonKind::Kill,
            Vec::new(),
            true,
        )
        .expect("a kill has no reason root");
        assert!(!recipe.is_high_priority());
        let signal = Signal::Exit {
            from: source,
            origin: ResidentSignalExitOrigin::LocalAlias(alias),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: true,
        };
        assert!(!is_high_priority(&signal));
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
        let ResidentSystemTaskReplyResult::SystemTask(result) = result else {
            panic!("the fixture inspects only Boolean system-task replies")
        };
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
    fn selected_receive_trace_structure_change_rejects_stale_credit_and_retries_exact_recipe() {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let domain = dreamvm_term::VmIdentityDomain::new();
        let sender = domain.mint_pid(39, 0).expect("fixture sender");
        let receiver = domain.mint_pid(40, 0).expect("fixture receiver");
        let mut inbox = Inbox::new();
        let publication = inbox
            .prepare_resident_seq_trace_receive_publication(
                nil_word(),
                ResidentSeqTraceReceiveRecipe::new(
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("changed_message")),
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("changed_label")),
                    37,
                    38,
                    Some(sender.clone()),
                    receiver.clone(),
                    TraceTimestampSnapshot::Monotonic(9),
                ),
            )
            .unwrap_or_else(|_| panic!("the first destination snapshot prevalidates"));
        let PrevalidatedResidentSeqTraceReceivePublication {
            generation,
            reservation,
            roots,
            plan,
            last_count,
            serial,
            sender: observed_sender,
            receiver: observed_receiver,
            timestamp,
            output: _,
            _thread_bound: _,
        } = publication;
        inbox.removals = inbox.removals.checked_add(1).expect("fixture mutation");
        assert_eq!(
            inbox
                .cancel_message_insertion(reservation)
                .expect_err("the stale destination snapshot cannot commit"),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
        drop(plan.expect("the stale publication retains its build plan"));
        let recipe = ResidentSeqTraceReceiveRecipe::from_prepared_parts(
            roots.expect("the stale publication retains both owned roles"),
            last_count,
            serial,
            observed_sender,
            observed_receiver,
            timestamp,
        )
        .with_generation(generation);

        let retried = inbox
            .prepare_resident_seq_trace_receive_publication(nil_word(), recipe)
            .unwrap_or_else(|_| {
                panic!("the exact recipe retries against the new destination snapshot")
            });
        let recipe = restore_prevalidated_seq_trace_receive(retried);
        let (roots, _plan, last_count, serial, observed_sender, observed_receiver, timestamp) =
            recipe
                .into_prepared_parts()
                .unwrap_or_else(|_| panic!("the recovered recipe prepares again"));
        assert_eq!(
            roots[0].as_portable_atom().unwrap().as_str(),
            "changed_message"
        );
        assert_eq!(
            roots[1].as_portable_atom().unwrap().as_str(),
            "changed_label"
        );
        assert_eq!(last_count, 37);
        assert_eq!(serial, 38);
        assert_eq!(observed_sender, Some(sender));
        assert_eq!(
            observed_receiver,
            ResidentSeqTraceEventTarget::Receive(receiver)
        );
        assert_eq!(timestamp, TraceTimestampSnapshot::Monotonic(9));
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
        inbox.push_signal(Signal::link(linked.clone()));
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

        let Some(Signal::Link { from, .. }) = inbox.next_signal() else {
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
    fn selected_exit_relationship_cleanup_is_preflighted_and_exact() {
        let mut inbox = Inbox::new();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let linked = domain.mint_pid(34, 0).expect("link fixture pid");
        let leader = domain.mint_pid(35, 0).expect("leader fixture pid");
        inbox.push_signal(Signal::link(linked.clone()));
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
                    publication_epoch: None,
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident: false,
            _thread_bound: std::marker::PhantomData,
        }
    }

    fn monitor_ref(domain: &dreamvm_term::VmIdentityDomain, value: u32) -> Ref {
        domain
            .mint_ref([value, 0, 0])
            .expect("fixture reference belongs to the domain")
    }

    fn publish_reserved_message(inbox: &mut Inbox, value: i64, priority: bool) {
        let reservation = inbox
            .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, priority, 1)
            .expect("the fixture reserves one ordinary message");
        inbox.publish_reserved_messages(
            reservation,
            vec![
                dreamvm_term::execution_word_proof()
                    .small(value)
                    .expect("fixture small"),
            ]
            .into_boxed_slice(),
            None,
        );
    }

    fn publish_monitor_down(
        inbox: &mut Inbox,
        monitor_ref: Ref,
        value: i64,
        priority: bool,
        traced: bool,
    ) {
        let token = if traced {
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                1, 2, false, false, false, false, false, false, None,
            ))
        } else {
            InboxMessageTokenPurpose::Preserve
        };
        let root_count = if traced { 2 } else { 1 };
        let reservation = inbox
            .reserve_monitor_down_message_insertion(monitor_ref, token, priority, root_count)
            .expect("the fixture reserves one monitor DOWN");
        let proof = dreamvm_term::execution_word_proof();
        let mut roots = Vec::with_capacity(root_count);
        roots.push(proof.small(value).expect("fixture small"));
        if traced {
            roots.push(proof.small(value + 100).expect("fixture trace label"));
        }
        inbox.publish_reserved_messages(reservation, roots.into_boxed_slice(), None);
    }

    #[test]
    fn selected_mailbox_await_scan_is_independent_and_priority_first() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        publish_reserved_message(&mut inbox, 5, true);
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();
        let ordinary_save = inbox.save_ptr;

        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let priority = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("priority candidate")
            .expect("priority message exists");
        let observed = inbox
            .with_resident_mailbox_await_candidate_words(&priority, |message, _| message)
            .expect("priority candidate remains exact");
        assert_eq!(observed, proof.small(5).expect("fixture small"));
        assert_eq!(inbox.save_ptr, ordinary_save);
        assert_eq!(inbox.priority_save_ptr, 1);

        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &priority)
            .expect("advance independent cursor");
        let ordinary = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("ordinary candidate")
            .expect("ordinary message exists");
        let observed = inbox
            .with_resident_mailbox_await_candidate_words(&ordinary, |message, _| message)
            .expect("ordinary candidate remains exact");
        assert_eq!(observed, proof.small(10).expect("fixture small"));
        assert_eq!(inbox.save_ptr, ordinary_save);
        assert_eq!(inbox.priority_save_ptr, 1);
    }

    #[test]
    fn selected_mailbox_await_claim_and_commit_shift_but_never_reset_save_ptrs() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        publish_reserved_message(&mut inbox, 30, false);
        publish_reserved_message(&mut inbox, 5, true);
        inbox.save_ptr = 2;
        inbox.priority_save_ptr = 1;

        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let priority = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("priority candidate")
            .expect("priority message exists");
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &priority)
            .expect("skip unmatched priority");
        let first = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("first ordinary candidate")
            .expect("ordinary message exists");
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &first)
            .expect("skip first ordinary");
        let matched = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("matched ordinary candidate")
            .expect("second ordinary message exists");
        let message = inbox
            .claim_resident_mailbox_await_candidate(&matched)
            .expect("claim matched message");
        assert_eq!(message, proof.small(20).expect("fixture small"));
        assert_eq!(inbox.save_ptr, 2, "claim does not change bytecode cursor");
        assert_eq!(inbox.priority_save_ptr, 1);

        assert!(matches!(
            inbox.commit_resident_mailbox_await_candidate(matched),
            ResidentInboxMsgToken::Undefined
        ));
        assert_eq!(
            inbox.save_ptr, 1,
            "ordinary cursor stays on the same logical third message"
        );
        assert_eq!(
            inbox.priority_save_ptr, 1,
            "an ordinary removal cannot reset the priority cursor"
        );
        let Some(InboxEntry::Message { term, .. }) = inbox.entries.get(1) else {
            panic!("the third message remains at the shifted save pointer")
        };
        assert_eq!(*term, proof.small(30).expect("fixture small"));
    }

    #[test]
    fn selected_mailbox_await_priority_removal_shifts_only_the_priority_cursor() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        publish_reserved_message(&mut inbox, 5, true);
        publish_reserved_message(&mut inbox, 6, true);
        inbox.save_ptr = 1;
        inbox.priority_save_ptr = 2;

        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let matched = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("priority candidate")
            .expect("priority message exists");
        let message = inbox
            .claim_resident_mailbox_await_candidate(&matched)
            .expect("claim priority message");
        assert_eq!(message, proof.small(5).expect("fixture small"));
        assert!(matches!(
            inbox.commit_resident_mailbox_await_candidate(matched),
            ResidentInboxMsgToken::Undefined
        ));

        assert_eq!(inbox.priority_save_ptr, 1);
        assert_eq!(
            inbox.save_ptr, 1,
            "a priority removal cannot disturb the ordinary bytecode cursor"
        );
        let Some(InboxEntry::Message { term, .. }) = inbox.priority_messages.front() else {
            panic!("the second priority message remains at the shifted cursor")
        };
        assert_eq!(*term, proof.small(6).expect("fixture small"));
    }

    #[test]
    fn selected_mailbox_await_cursor_restarts_after_unrelated_removal() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let first = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("first candidate")
            .expect("first message exists");
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &first)
            .expect("advance independent cursor");
        let _ = inbox.remove_entry(0);

        let restarted = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("cursor generation refreshes")
            .expect("remaining message is rescanned");
        let observed = inbox
            .with_resident_mailbox_await_candidate_words(&restarted, |message, _| message)
            .expect("restarted candidate remains exact");
        assert_eq!(observed, proof.small(20).expect("fixture small"));
    }

    #[test]
    fn selected_monitor_down_carrier_keeps_one_cold_pointer() {
        assert_eq!(
            std::mem::size_of::<ResidentMonitorDownMessageBox>(),
            std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn selected_monitor_down_removal_preserves_wrong_ref_and_reconciles_ordinary_lane() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = monitor_ref(&domain, 41);
        let wrong = monitor_ref(&domain, 42);
        let from = domain.mint_pid(7, 0).expect("fixture pid");
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, target.clone(), 20, false, true);
        inbox.push_signal(Signal::link(from));
        publish_reserved_message(&mut inbox, 30, false);
        inbox.signal_floor = 2;
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();

        assert!(inbox.has_delivered_monitor_down(&target));
        let before = inbox.publication_snapshot();
        assert!(!inbox.remove_delivered_monitor_down(&wrong));
        assert_eq!(inbox.publication_snapshot(), before);
        assert_eq!(inbox.resident_root_counts(), (3, 1));
        assert_eq!(inbox.signal_floor, 2);

        assert!(inbox.remove_delivered_monitor_down(&target));
        assert!(!inbox.has_delivered_monitor_down(&target));
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        assert_eq!(inbox.signal_floor, 1);
        assert_eq!(inbox.removals, before.removals.wrapping_add(1));
        assert_eq!(inbox.save_ptr, 0);
        assert_eq!(inbox.priority_save_ptr, 0);

        let proof = dreamvm_term::execution_word_proof();
        let mut payloads = Vec::new();
        let authority = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                payloads.push(*word);
            }
        });
        authority.retain();
        assert_eq!(
            payloads,
            [10, 30].map(|value| proof.small(value).expect("fixture small"))
        );
    }

    #[test]
    fn stale_seq_event_publication_releases_seat_without_queue_or_count_changes() {
        let service = crate::SeqTraceResetGeneration::new();
        let mut inbox = Inbox::new();
        let mut publication = message_postcommit(&mut inbox, 17, false);
        let before = inbox.publication_snapshot();
        let SchedulerResidentInboxPostcommitKind::Message {
            event_generation, ..
        } = &mut publication.kind
        else {
            unreachable!("the fixture prepares a message publication")
        };
        *event_generation = Some(service.stamp());
        service.advance().expect("one checked reset advances");
        inbox
            .prepare_scheduler_resident_inbox_postcommit(publication)
            .publish();
        assert_eq!(inbox.publication_snapshot(), before);
        assert_eq!(inbox.resident_root_counts(), (0, 0));
        let fresh = message_postcommit(&mut inbox, 23, false);
        inbox
            .prepare_scheduler_resident_inbox_postcommit(fresh)
            .publish();
        assert_eq!(inbox.resident_root_counts(), (1, 0));
    }

    #[test]
    fn selected_seq_trace_stamp_rejects_another_vm_at_the_same_generation() {
        let source = crate::SeqTraceResetGeneration::new();
        let destination = crate::SeqTraceResetGeneration::new();
        let mut metadata = trace_metadata();
        metadata.admit_destination(&source);
        assert!(metadata.is_current());
        metadata.admit_destination(&destination);
        assert!(!metadata.is_current());
        destination.advance().expect("the destination can advance");
        assert!(!metadata.is_current());
    }

    #[test]
    fn selected_seq_trace_stale_scrub_preserves_fresh_token_and_label_roots() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let service = crate::SeqTraceResetGeneration::new();
        let old_ref = monitor_ref(&domain, 73);
        let fresh_ref = monitor_ref(&domain, 74);
        let mut inbox = Inbox::new();
        inbox.bind_seq_trace_generation(service.clone());
        publish_monitor_down(&mut inbox, old_ref.clone(), 10, false, true);
        service.advance().expect("one checked reset advances");
        publish_monitor_down(&mut inbox, fresh_ref.clone(), 20, true, true);
        assert_eq!(inbox.resident_root_counts(), (2, 2));
        inbox.clear_stale_seq_trace_tokens();
        assert_eq!(inbox.resident_root_counts(), (2, 1));
        assert!(inbox.has_delivered_monitor_down(&old_ref));
        assert!(inbox.has_delivered_monitor_down(&fresh_ref));
        let mut labels = Vec::new();
        inbox
            .visit_roots_mut(|kind, word| {
                if kind == InboxRootKind::SeqTraceLabel {
                    labels.push(*word);
                }
            })
            .retain();
        assert_eq!(
            labels,
            vec![
                dreamvm_term::execution_word_proof()
                    .small(120)
                    .expect("fresh label")
            ]
        );
        inbox.clear_stale_seq_trace_tokens();
        assert_eq!(inbox.resident_root_counts(), (2, 1));
    }

    #[test]
    fn selected_seq_trace_reset_preserves_monitor_down_and_exact_message_roots() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let priority_ref = monitor_ref(&domain, 71);
        let ordinary_ref = monitor_ref(&domain, 72);
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, priority_ref.clone(), 1, true, true);
        publish_monitor_down(&mut inbox, ordinary_ref.clone(), 2, false, true);
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();
        assert_eq!(inbox.resident_root_counts(), (3, 2));

        inbox.clear_message_tokens();
        assert_eq!(inbox.resident_root_counts(), (3, 0));
        assert_eq!(inbox.save_ptr, 2);
        assert_eq!(inbox.priority_save_ptr, 1);
        let mut roots = 0;
        inbox
            .visit_roots_mut(|kind, _| {
                assert_eq!(kind, InboxRootKind::Message);
                roots += 1;
            })
            .retain();
        assert_eq!(roots, 3);
        assert!(inbox.remove_delivered_monitor_down(&priority_ref));
        assert!(inbox.remove_delivered_monitor_down(&ordinary_ref));
        assert_eq!(inbox.resident_root_counts(), (1, 0));
        inbox.clear_message_tokens();
        assert_eq!(inbox.resident_root_counts(), (1, 0));
    }

    #[test]
    fn selected_monitor_down_removal_is_priority_first_and_root_exact() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = monitor_ref(&domain, 51);
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, target.clone(), 1, true, true);
        publish_reserved_message(&mut inbox, 2, true);
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();

        assert_eq!(inbox.resident_root_counts(), (3, 1));
        assert!(inbox.remove_delivered_monitor_down(&target));
        assert_eq!(inbox.priority_messages.len(), 1);
        assert_eq!(inbox.entries.len(), 1);
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        assert_eq!(inbox.save_ptr, 0);
        assert_eq!(inbox.priority_save_ptr, 0);
        assert_eq!(inbox.removals, 1);

        let proof = dreamvm_term::execution_word_proof();
        let mut payloads = Vec::new();
        let authority = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                payloads.push(*word);
            }
        });
        authority.retain();
        assert_eq!(
            payloads,
            [2, 10].map(|value| proof.small(value).expect("fixture small"))
        );
    }

    #[test]
    fn selected_monitor_down_reservation_rejection_preserves_inbox() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = monitor_ref(&domain, 61);
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        inbox.save_ptr = inbox.entries.len();
        let before = inbox.publication_snapshot();

        let rejection = inbox.reserve_monitor_down_message_insertion(
            target,
            InboxMessageTokenPurpose::Preserve,
            false,
            2,
        );
        assert!(matches!(
            rejection,
            Err(InboxMessageInsertionReservationRejection::RootArity)
        ));
        assert_eq!(inbox.publication_snapshot(), before);
        assert_eq!(inbox.resident_root_counts(), (1, 0));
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
    fn mixed_signal_mutations_preserve_count_and_signal_free_prefix() {
        let reconcile = |inbox: &Inbox| {
            assert_eq!(inbox.signal_count, inbox.scan_signal_len());
            assert!(inbox.signal_floor <= inbox.entries.len());
            assert!(
                inbox
                    .entries
                    .iter()
                    .take(inbox.signal_floor)
                    .all(|entry| matches!(entry, InboxEntry::Message { .. }))
            );
            assert_eq!(inbox.signal_is_empty(), inbox.signal_count == 0);
            assert_eq!(inbox.signal_len(), inbox.scan_signal_len());
            let expected: Vec<_> = inbox
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    InboxEntry::Signal(signal) => Some(signal.as_ref()),
                    InboxEntry::Message { .. } => None,
                })
                .collect();
            let observed: Vec<_> = inbox.signal_iter().collect();
            assert_eq!(observed.len(), expected.len());
            assert!(
                observed
                    .iter()
                    .zip(&expected)
                    .all(|(left, right)| std::ptr::eq(*left, *right))
            );
            let mut expected_roles = Vec::new();
            for signal in expected {
                signal.execution_root_count(|role| {
                    expected_roles.push(inbox_signal_root_kind(role));
                });
            }
            let mut observed_roles = Vec::new();
            inbox.resident_signal_root_counts(|role| observed_roles.push(role));
            assert_eq!(observed_roles, expected_roles);
        };
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        inbox.push_signal(Signal::DeferredMessage { id: 1 });
        publish_reserved_message(&mut inbox, 20, false);
        inbox.push_signal(Signal::DeferredMessage { id: 2 });
        publish_reserved_message(&mut inbox, 5, true);
        reconcile(&inbox);

        let (index, signal) = inbox.take_next_queued_signal().expect("first signal");
        assert_eq!(index, 1);
        assert!(matches!(signal, Signal::DeferredMessage { id: 1 }));
        reconcile(&inbox);
        inbox.restore_signal_in_place(index, signal);
        reconcile(&inbox);

        assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
        assert_eq!(inbox.signal_floor, 0, "removal shifts the original floor");
        reconcile(&inbox);
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::DeferredMessage { id: 1 })
        ));
        reconcile(&inbox);

        let (index, id) = inbox
            .take_next_deferred_message_signal()
            .expect("second signal");
        assert_eq!((index, id), (1, 2));
        reconcile(&inbox);
        inbox.restore_signal_in_place(index, Signal::DeferredMessage { id });
        reconcile(&inbox);
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::DeferredMessage { id: 2 })
        ));
        reconcile(&inbox);
        publish_reserved_message(&mut inbox, 30, false);
        inbox.push_signal(Signal::DeferredMessage { id: 3 });
        reconcile(&inbox);
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::DeferredMessage { id: 3 })
        ));
        reconcile(&inbox);
        assert!(inbox.next_signal().is_none());
        reconcile(&inbox);
        assert_eq!(
            inbox.message_len(),
            3,
            "signal mutation preserves both message lanes"
        );
    }

    #[test]
    fn signal_iterator_keeps_root_census_and_kill_order_after_a_cold_prefix() {
        for prefix in [0, 1, 1024] {
            let mut inbox = Inbox::new();
            for value in 0..prefix {
                publish_reserved_message(&mut inbox, value, false);
            }
            assert_eq!(inbox.signal_iter().count(), 0);
            assert!(!inbox.has_high_priority_signal());
            assert!(!inbox.has_pending_direct_kill());
            assert!(!inbox.has_system_task_signal());
            let mut roles = Vec::new();
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert!(roles.is_empty());

            let domain = dreamvm_term::VmIdentityDomain::new();
            let requester = domain.mint_pid(43, 0).expect("requester fixture pid");
            let request_id = dreamvm_term::execution_word_proof().small(71).unwrap();
            inbox.push_signal(Signal::SystemTask {
                request_id: crate::signal_queue::ResidentSignalRoot::unpublished(request_id),
                requester: requester.clone(),
                kind: SystemTaskKind::GarbageCollect {
                    mode: crate::GcRequest::Major,
                },
            });
            // The sole rooted signal may be withdrawn while only ordinary
            // messages remain. Its root returns with the same restored source.
            let (index, signal) = inbox.take_next_queued_signal().unwrap();
            assert_eq!(inbox.signal_len(), 0);
            assert_eq!(inbox.signal_iter().count(), 0);
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert!(roles.is_empty());
            let mut signal_roots = 0;
            inbox
                .visit_roots_mut(|role, _| {
                    signal_roots += usize::from(role != InboxRootKind::Message);
                })
                .retain();
            assert_eq!(signal_roots, 0);
            inbox.restore_signal_in_place(index, signal);
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert_eq!(roles, [InboxRootKind::SignalSystemTaskRequestId]);
            roles.clear();

            publish_reserved_message(&mut inbox, 2000, false);
            inbox.push_signal(Signal::Exit {
                from: requester,
                origin: ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            assert!(
                !inbox.has_high_priority_signal(),
                "kill cannot pass the earlier request"
            );
            assert!(inbox.has_pending_direct_kill());
            assert!(inbox.has_system_task_signal());
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert_eq!(roles, [InboxRootKind::SignalSystemTaskRequestId]);
            let mut visited = Vec::new();
            inbox
                .visit_roots_mut(|role, word| {
                    if role == InboxRootKind::SignalSystemTaskRequestId {
                        visited.push(*word);
                    }
                })
                .retain();
            assert_eq!(visited, [request_id]);

            let (index, signal) = inbox.take_next_queued_signal().unwrap();
            assert_eq!(index, prefix as usize);
            assert!(inbox.signal_floor > 0 || prefix == 0);
            assert!(!inbox.has_system_task_signal());
            assert!(inbox.has_high_priority_signal());
            inbox.restore_signal_in_place(index, signal);
            assert!(!inbox.has_high_priority_signal());
            assert!(inbox.has_system_task_signal());
            if prefix != 0 {
                assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
            }
            let (index, signal) = inbox.take_next_queued_signal().unwrap();
            assert!(matches!(signal, Signal::SystemTask { .. }));
            inbox.discard_signal_slot(index);
            assert!(inbox.has_high_priority_signal());
            assert!(matches!(
                inbox.next_signal(),
                Some(Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                })
            ));
            assert_eq!(inbox.signal_iter().count(), 0);
            assert!(!inbox.has_pending_direct_kill());
            let mut roles = Vec::new();
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert!(roles.is_empty());
        }
    }

    #[test]
    fn selected_signal_fold_terminals_preserve_prefix_indices_and_late_kill() {
        for prefix in [0, 1, 1024] {
            for priority in [false, true] {
                let domain = dreamvm_term::VmIdentityDomain::new();
                let from = domain.mint_pid(71, 0).expect("fixture pid");
                let exit = || Signal::Exit {
                    from: from.clone(),
                    origin: ResidentSignalExitOrigin::LocalSource,
                    reason: ExitReason::Normal,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                };
                let mut inbox = Inbox::new();
                for value in 0..prefix {
                    publish_reserved_message(&mut inbox, value as i64, false);
                }
                // Advance the existing floor through real signal removal,
                // rather than assigning a guessed floor in this fixture.
                inbox.push_signal(Signal::DeferredMessage { id: 71 });
                assert!(matches!(
                    inbox.next_signal(),
                    Some(Signal::DeferredMessage { id: 71 })
                ));
                assert_eq!(inbox.signal_floor, prefix);
                inbox.push_signal(exit());
                let generation = core::num::NonZeroU64::new(71).unwrap();
                let wrong = core::num::NonZeroU64::new(72).unwrap();
                let source = inbox
                    .install_resident_signal_fold_placeholder(generation)
                    .expect("the real exit becomes the exact marker");
                let before = inbox.publication_snapshot();
                assert!(
                    inbox
                        .reserve_resident_signal_fold_publication(wrong, priority, 1, None)
                        .is_err()
                );
                assert!(!inbox.discard_resident_signal_fold_placeholder(wrong));
                let source = inbox
                    .restore_resident_signal_fold_placeholder(wrong, source)
                    .expect_err("a stale generation returns the same source");
                assert_eq!(inbox.publication_snapshot(), before);
                let reservation = inbox
                    .reserve_resident_signal_fold_publication(generation, priority, 1, None)
                    .expect("the physical marker reserves its conversion");
                assert_eq!(reservation.index, prefix);
                let reserved = inbox.publication_snapshot();
                inbox
                    .cancel_resident_signal_fold_publication(reservation)
                    .unwrap();
                assert_eq!(inbox.publication_snapshot(), reserved);
                inbox
                    .restore_resident_signal_fold_placeholder(generation, source)
                    .expect("cancellation restores the original exit");
                assert!(matches!(&inbox.entries[prefix], InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::Exit { from: actual, reason: ExitReason::Normal, .. } if actual == &from)));

                let source = inbox
                    .install_resident_signal_fold_placeholder(wrong)
                    .unwrap();
                assert!(matches!(
                    source,
                    Signal::Exit {
                        reason: ExitReason::Normal,
                        ..
                    }
                ));
                let reservation = inbox
                    .reserve_resident_signal_fold_publication(wrong, priority, 1, None)
                    .unwrap();
                let folded = dreamvm_term::execution_word_proof().small(2001).unwrap();
                inbox.publish_resident_signal_fold(reservation, folded, ResidentInboxMsgToken::Nil);
                assert_eq!(inbox.signal_count, 0);
                assert_eq!(inbox.message_len(), prefix + 1);
                assert_eq!(inbox.resident_root_counts(), (prefix + 1, 0));
                let mut payloads = Vec::new();
                inbox
                    .visit_roots_mut(|role, word| {
                        if role == InboxRootKind::Message {
                            payloads.push(*word);
                        }
                    })
                    .retain();
                let mut expected = (0..prefix)
                    .map(|value| {
                        dreamvm_term::execution_word_proof()
                            .small(value as i64)
                            .unwrap()
                    })
                    .collect::<Vec<_>>();
                if priority {
                    expected.insert(0, folded);
                } else {
                    expected.push(folded);
                }
                assert_eq!(
                    payloads, expected,
                    "conversion retains both original lane orders"
                );

                inbox.push_signal(exit());
                let discarded = core::num::NonZeroU64::new(73).unwrap();
                let source = inbox
                    .install_resident_signal_fold_placeholder(discarded)
                    .unwrap();
                assert!(matches!(
                    source,
                    Signal::Exit {
                        reason: ExitReason::Normal,
                        ..
                    }
                ));
                inbox.push_signal(Signal::Exit {
                    from: from.clone(),
                    origin: ResidentSignalExitOrigin::LocalSource,
                    reason: ExitReason::Kill,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
                let floor = inbox.signal_floor;
                if prefix > 0 {
                    assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
                    assert_eq!(inbox.signal_floor, floor - 1);
                }
                assert!(inbox.has_pending_direct_kill());
                assert!(
                    !inbox.has_high_priority_signal(),
                    "the late kill cannot overtake the marker"
                );
                assert_eq!(
                    inbox.next_resident_signal_fold_placeholder(),
                    Some(discarded)
                );
                inbox
                    .restore_resident_signal_fold_placeholder(discarded, source)
                    .expect("the same source restores after a below-floor removal");
                let restored = inbox
                    .install_resident_signal_fold_placeholder(discarded)
                    .unwrap();
                assert!(matches!(
                    restored,
                    Signal::Exit {
                        reason: ExitReason::Normal,
                        ..
                    }
                ));
                assert!(inbox.discard_resident_signal_fold_placeholder(discarded));
                assert_eq!(inbox.signal_count, 1);
                assert!(matches!(
                    inbox.next_signal(),
                    Some(Signal::Exit {
                        reason: ExitReason::Kill,
                        ..
                    })
                ));
                assert_eq!(inbox.signal_count, inbox.scan_signal_len());
                assert!(
                    inbox
                        .entries
                        .iter()
                        .take(inbox.signal_floor)
                        .all(|entry| matches!(entry, InboxEntry::Message { .. }))
                );
            }
        }
    }

    #[test]
    fn selected_signal_fold_priority_publication_preserves_exact_lane_order() {
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        let generation = core::num::NonZeroU64::new(1).expect("nonzero generation");
        inbox.push_signal(Signal::ResidentSignalFold { generation });
        publish_reserved_message(&mut inbox, 20, false);

        let reservation = inbox
            .reserve_resident_signal_fold_publication(generation, true, 1, None)
            .expect("the unchanged marker reserves one priority terminal");
        let folded = dreamvm_term::execution_word_proof()
            .small(99)
            .expect("fixture folded message");
        inbox.publish_resident_signal_fold(reservation, folded, ResidentInboxMsgToken::Nil);

        let mut payloads = Vec::new();
        let authority = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                payloads.push(*word);
            }
        });
        authority.retain();
        let proof = dreamvm_term::execution_word_proof();
        assert_eq!(
            payloads,
            [99, 10, 20].map(|value| proof.small(value).expect("fixture small")),
            "one priority fold precedes existing ordinary FIFO without reordering it"
        );
        assert_eq!(inbox.signal_len(), 0);
        assert_eq!(inbox.resident_root_counts(), (3, 0));
    }

    #[test]
    fn selected_signal_fold_refusal_keeps_the_marker_and_counters_unchanged() {
        let mut inbox = Inbox::new();
        let generation = core::num::NonZeroU64::new(7).expect("nonzero generation");
        inbox.push_signal(Signal::ResidentSignalFold { generation });
        let before = inbox.publication_snapshot();
        let reservation = inbox
            .reserve_resident_signal_fold_publication(generation, false, 1, None)
            .expect("one exact terminal reservation");
        inbox
            .cancel_resident_signal_fold_publication(reservation)
            .expect("the unchanged marker cancels its terminal");
        let after = inbox.publication_snapshot();
        assert_eq!(after.entries_len, before.entries_len);
        assert_eq!(after.priority_messages_len, before.priority_messages_len);
        assert_eq!(after.message_counts, before.message_counts);
        assert_eq!(after.signal_count, before.signal_count);
        assert_eq!(after.save_ptr, before.save_ptr);
        assert_eq!(after.priority_save_ptr, before.priority_save_ptr);
        assert_eq!(after.signal_floor, before.signal_floor);
        assert_eq!(after.removals, before.removals);
        assert_eq!(
            inbox.next_resident_signal_fold_placeholder(),
            Some(generation)
        );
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

    fn poll_liveness(wait: &mut dreamvm_resources::ProcessLivenessWait) -> std::task::Poll<bool> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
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
    fn hard_load_reply_preserves_fatal_and_unrelated_fifo_and_receive_cursor() {
        let mut inbox = Inbox::new();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(7, 0)
            .unwrap();
        inbox.push_signal(Signal::Exit {
            from: from.clone(),
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        inbox.push_signal(Signal::link(from.clone()));
        let (other_ack, mut other_wait) = dreamvm_resources::ProcessLivenessAck::channel();
        inbox.push_signal(Signal::ProcessLivenessReply {
            fence: other_ack.into_reply_fence(),
        });
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let mut fence = ack.into_reply_fence();
        fence.mark_alive();
        assert!(fence.matches_wait(&wait));
        assert!(!fence.matches_wait(&other_wait));
        inbox.push_signal(Signal::ProcessLivenessReply { fence });
        inbox.save_ptr = inbox.entries.len();
        let before_save = inbox.save_ptr;
        let before_signals = inbox.signal_count;
        let selected = inbox.take_hard_load_liveness_reply(&wait).unwrap();
        assert_eq!(inbox.save_ptr, before_save - 1);
        assert_eq!(inbox.signal_count, before_signals - 1);
        assert!(poll_liveness(&mut wait).is_pending());
        selected.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
        assert!(poll_liveness(&mut other_wait).is_pending());
        assert!(inbox.take_hard_load_liveness_reply(&wait).is_none());
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(
            matches!(inbox.next_signal(), Some(Signal::Link { from: actual, .. }) if actual == from)
        );
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::ProcessLivenessReply { .. })
        ));
    }

    #[test]
    fn non_liveness_retirement_preserves_the_exact_staged_signal() {
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(7, 0)
            .expect("fixture pid");
        let entry = StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(
            Signal::link(from.clone()),
        )));

        let entry = match entry.retire_selected_process_liveness_request() {
            Ok(_) => panic!("a relationship signal is not a liveness request"),
            Err(entry) => entry,
        };
        let StagedEntry::Signal(signal) = entry else {
            panic!("rejected retirement returns the original signal entry")
        };
        assert!(matches!(
            signal.into_resident_signal(),
            ResidentStagedSignal::Identity(Signal::Link { from: actual, .. }) if actual == from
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

    #[test]
    fn owned_authored_send_target_reserves_one_message_root_and_recovers_both_build_roots() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let recipe = ResidentSendTraceRecipe::with_owned_target(
            OwnedTerm::portable_small(41).expect("portable message"),
            domain.mint_pid(1, 0).expect("fixture tracee"),
            OwnedTerm::portable_small(99).expect("portable authored target"),
            ResidentSendTraceOperation::Send,
            dreamvm_trace::message::TraceTimestampSnapshot::None,
        );
        let mut inbox = Inbox::new();
        let publication = inbox
            .prepare_resident_send_trace_publication(nil_word(), recipe)
            .unwrap_or_else(|_| panic!("the owned-target recipe prevalidates"));
        assert_eq!(
            publication.reservation.root_count, 1,
            "two immutable build inputs collapse into one resident trace-message root",
        );
        assert_eq!(
            publication.roots.as_ref().map(Vec::len),
            Some(2),
            "the retry carrier keeps the message and authored target distinct",
        );
        let recipe = restore_prevalidated_send_trace(publication);
        assert_eq!(
            inbox.message_counts.0, 0,
            "restoring a prepublication refusal leaves mailbox accounting unchanged",
        );

        let (roots, plan, tracee, target, operation, timestamp) = recipe
            .into_prepared_parts()
            .unwrap_or_else(|_| panic!("the recovered owned-target recipe prepares"));
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].as_portable_small(), Some(41));
        assert_eq!(roots[1].as_portable_small(), Some(99));
        assert!(target.is_none());
        drop(plan);

        let restored = ResidentSendTraceRecipe::from_prepared_parts(
            roots, tracee, target, operation, timestamp,
        );
        let (roots, plan, _, target, _, _) = restored
            .into_prepared_parts()
            .unwrap_or_else(|_| panic!("one rejected publication recovers the exact recipe"));
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].as_portable_small(), Some(41));
        assert_eq!(roots[1].as_portable_small(), Some(99));
        assert!(target.is_none());
        drop(plan);
    }
}
