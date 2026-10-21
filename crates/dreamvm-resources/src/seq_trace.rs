//! Sequential-trace token and generation types.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_term::{OwnedTerm, Pid};
use erly_symbols::Atom;

/// Shared scalar service owned by the VM's process directory.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SeqTraceResetGeneration(Arc<AtomicU64>);

impl SeqTraceResetGeneration {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1)))
    }

    pub fn stamp(&self) -> SeqTraceGenerationStamp {
        SeqTraceGenerationStamp {
            service: self.clone(),
            observed: self.0.load(Ordering::Acquire),
        }
    }

    pub fn invalid_stamp(&self) -> SeqTraceGenerationStamp {
        SeqTraceGenerationStamp {
            service: self.clone(),
            observed: 0,
        }
    }

    /// Invalidate older local tokens at one checked publication point.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` without mutation when the generation is exhausted.
    #[allow(
        clippy::result_unit_err,
        reason = "generation exhaustion is the sole refusal and retains the current stamp"
    )]
    pub fn advance(&self) -> Result<(), ()> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map(|_| ())
            .map_err(|_| ())
    }

    pub fn same_service(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for SeqTraceResetGeneration {
    fn default() -> Self {
        Self::new()
    }
}

/// Exact VM provenance and the generation observed by one local token.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SeqTraceGenerationStamp {
    service: SeqTraceResetGeneration,
    observed: u64,
}

impl SeqTraceGenerationStamp {
    /// Whether the exact VM still admits this token generation.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.service.0.load(Ordering::Acquire) == self.observed
    }

    pub fn same_generation(&self, other: &Self) -> bool {
        self.observed == other.observed && self.service.same_service(&other.service)
    }

    pub fn belongs_to(&self, service: &SeqTraceResetGeneration) -> bool {
        self.service.same_service(service)
    }
}

/// Boolean component of a process sequential-trace token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqTraceFlag {
    /// Emit send events.
    Send,
    /// Emit receive events.
    Receive,
    /// Emit explicit print events.
    Print,
    /// Attach an ordinary timestamp.
    Timestamp,
    /// Attach a monotonic timestamp.
    MonotonicTimestamp,
    /// Attach a strict monotonic timestamp.
    StrictMonotonicTimestamp,
}

/// Rootless sender identity carried by OTP's sequential-trace token.
///
/// Ordinary sends name their process. A refused distributed spawn replies on
/// behalf of the receiving node, so its token retains the node atom instead.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum SeqTraceSender {
    Pid(Pid),
    Node(Atom),
}

impl From<Pid> for SeqTraceSender {
    fn from(pid: Pid) -> Self {
        Self::Pid(pid)
    }
}

pub const fn seq_trace_counter_from_serial(serial: i64) -> u64 {
    (serial as u64) & ((1_u64 << 60) - 1)
}

pub const fn seq_trace_serial_from_counter(counter: u64) -> i64 {
    ((counter << 4) as i64) >> 4
}

/// Metadata for a sequential-trace token without term payload.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceMetadata {
    pub generation: Option<SeqTraceGenerationStamp>,
    pub serial_prev: i64,
    pub serial_curr: i64,
    pub send: bool,
    pub recv: bool,
    pub print: bool,
    pub timestamp: bool,
    pub monotonic_timestamp: bool,
    pub strict_monotonic_timestamp: bool,
    pub sender: Option<SeqTraceSender>,
}

impl ResidentSeqTraceMetadata {
    /// Scalar token state not yet admitted to a counter generation.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new_unadmitted(
        serial_prev: i64,
        serial_curr: i64,
        send: bool,
        recv: bool,
        print: bool,
        timestamp: bool,
        monotonic_timestamp: bool,
        strict_monotonic_timestamp: bool,
        sender: Option<SeqTraceSender>,
    ) -> Self {
        Self {
            generation: None,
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

    #[doc(hidden)]
    pub fn selected_default(
        generation: SeqTraceGenerationStamp,
        sender: Pid,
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
            sender: Some(sender.into()),
        }
    }

    /// Read one validated sequential-token flag.
    #[doc(hidden)]
    pub fn selected_flag(&self, flag: SeqTraceFlag) -> bool {
        match flag {
            SeqTraceFlag::Send => self.send,
            SeqTraceFlag::Receive => self.recv,
            SeqTraceFlag::Print => self.print,
            SeqTraceFlag::Timestamp => self.timestamp,
            SeqTraceFlag::MonotonicTimestamp => self.monotonic_timestamp,
            SeqTraceFlag::StrictMonotonicTimestamp => self.strict_monotonic_timestamp,
        }
    }

    /// Replace one validated flag on an unpublished metadata snapshot.
    #[doc(hidden)]
    pub fn selected_replace_flag(&mut self, flag: SeqTraceFlag, value: bool) {
        match flag {
            SeqTraceFlag::Send => self.send = value,
            SeqTraceFlag::Receive => self.recv = value,
            SeqTraceFlag::Print => self.print = value,
            SeqTraceFlag::Timestamp => self.timestamp = value,
            SeqTraceFlag::MonotonicTimestamp => self.monotonic_timestamp = value,
            SeqTraceFlag::StrictMonotonicTimestamp => {
                self.strict_monotonic_timestamp = value;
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

    /// Reconstruct the header receive hop before the wire's argument-list serial.
    #[doc(hidden)]
    pub fn selected_dist_spawn_header(&self) -> Self {
        let mut header = self.clone();
        header.serial_curr = seq_trace_serial_from_counter(
            seq_trace_counter_from_serial(self.serial_curr).wrapping_sub(1),
        );
        header
    }

    /// Prepare the local child's synthetic reply hop from its inherited serial.
    #[doc(hidden)]
    pub fn selected_spawn_reply(&self, child: impl Into<SeqTraceSender>) -> Self {
        let mut reply = self.clone();
        reply.serial_prev = self.serial_curr;
        reply.serial_curr = seq_trace_serial_from_counter(
            seq_trace_counter_from_serial(self.serial_curr).wrapping_add(1),
        );
        reply.sender = Some(child.into());
        reply
    }

    /// Materialize an owned token around an immutable term graph.
    #[doc(hidden)]
    pub fn with_owned_label(self, label: OwnedTerm) -> OwnedSeqTraceToken {
        OwnedSeqTraceToken::new(label, self)
    }

    /// Convert this metadata and a label into an owned token.
    #[doc(hidden)]
    pub fn into_owned_token(self, label: OwnedTerm) -> OwnedSeqTraceToken {
        OwnedSeqTraceToken::new(label, self)
    }

    /// Deconstruct an owned token into its label and metadata.
    #[doc(hidden)]
    pub fn from_owned_token(token: OwnedSeqTraceToken) -> (OwnedTerm, Self) {
        token.into_parts()
    }

    /// Replace the local serials after a local send emission.
    #[doc(hidden)]
    pub fn selected_replace_serial(&mut self, previous: i64, current: i64) {
        self.serial_prev = previous;
        self.serial_curr = current;
    }

    /// Recover the sender, falling back to the local process owner.
    #[doc(hidden)]
    pub fn selected_sender(&self, owner: &Pid) -> SeqTraceSender {
        self.sender.clone().unwrap_or_else(|| owner.clone().into())
    }

    #[doc(hidden)]
    pub fn generation_stamp(&self) -> Option<SeqTraceGenerationStamp> {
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

    /// Bind a retained inbound token to the original destination reset owner.
    #[doc(hidden)]
    pub fn admit_destination(&mut self, service: &SeqTraceResetGeneration) {
        match &self.generation {
            None => self.generation = Some(service.stamp()),
            Some(stamp) if stamp.belongs_to(service) => {}
            Some(_) => self.generation = Some(service.invalid_stamp()),
        }
    }

    #[doc(hidden)]
    pub fn retain_scalar_contract(&self) {
        let Self {
            generation,
            serial_prev: _,
            serial_curr: _,
            send: _,
            recv: _,
            print: _,
            timestamp: _,
            monotonic_timestamp: _,
            strict_monotonic_timestamp: _,
            sender: _,
        } = self;
        let _: &Option<SeqTraceGenerationStamp> = generation;
    }

    #[doc(hidden)]
    pub const fn arriving_serial(&self) -> u64 {
        seq_trace_counter_from_serial(self.serial_curr)
    }

    #[doc(hidden)]
    pub fn into_wire_parts(self, owner: Pid) -> (i64, i64, SeqTraceSender, i64) {
        let Self {
            generation: _,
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
        let flags = (if send { 1 } else { 0 })
            | (if recv { 2 } else { 0 })
            | (if print { 4 } else { 0 })
            | (if timestamp { 8 } else { 0 })
            | (if strict_monotonic_timestamp { 16 } else { 0 })
            | (if monotonic_timestamp { 32 } else { 0 });
        let sender = sender.unwrap_or(SeqTraceSender::Pid(owner));
        (flags, serial_curr, sender, serial_prev)
    }

    #[doc(hidden)]
    pub fn into_receive_event_parts(self) -> (i64, i64, Option<SeqTraceSender>, i64) {
        let flags = self.selected_flag_bits();
        let (serial_prev, serial_curr) = self.selected_serial_pair();
        (flags, serial_curr, self.sender, serial_prev)
    }

    #[doc(hidden)]
    pub fn selected_introspect_parts(&self, owner: Pid) -> (i64, i64, SeqTraceSender, i64) {
        let flags = self.selected_flag_bits();
        let (serial_prev, serial_curr) = self.selected_serial_pair();
        let sender = self.sender.clone().unwrap_or(SeqTraceSender::Pid(owner));
        (flags, serial_curr, sender, serial_prev)
    }
}

/// Sequential trace token carrying a typed label and scalar metadata.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SeqTraceToken<L = OwnedTerm> {
    label: L,
    metadata: ResidentSeqTraceMetadata,
}

pub type OwnedSeqTraceToken = SeqTraceToken<OwnedTerm>;
pub type SelectedEtfSeqTraceToken = SeqTraceToken<Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>>;

impl<L> SeqTraceToken<L> {
    /// Construct one complete transport token.
    #[doc(hidden)]
    pub fn new(label: L, metadata: ResidentSeqTraceMetadata) -> Self {
        Self { label, metadata }
    }

    /// Construct one complete transport token from scalar fields.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn from_scalars(
        label: L,
        serial_prev: i64,
        serial_curr: i64,
        send: bool,
        recv: bool,
        print: bool,
        timestamp: bool,
        monotonic_timestamp: bool,
        strict_monotonic_timestamp: bool,
        sender: Option<SeqTraceSender>,
    ) -> Self {
        Self {
            label,
            metadata: ResidentSeqTraceMetadata::new_unadmitted(
                serial_prev,
                serial_curr,
                send,
                recv,
                print,
                timestamp,
                monotonic_timestamp,
                strict_monotonic_timestamp,
                sender,
            ),
        }
    }

    /// Borrow the immutable label without projecting its representation.
    #[doc(hidden)]
    pub const fn label(&self) -> &L {
        &self.label
    }

    /// Borrow the metadata.
    #[doc(hidden)]
    pub const fn metadata(&self) -> &ResidentSeqTraceMetadata {
        &self.metadata
    }

    /// Borrow the metadata mutably.
    #[doc(hidden)]
    pub fn metadata_mut(&mut self) -> &mut ResidentSeqTraceMetadata {
        &mut self.metadata
    }

    /// Whether the token belongs to its VM's active reset generation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.metadata.is_current()
    }

    /// Retain the exact scalar stamp for a derived sequential event.
    #[doc(hidden)]
    pub fn event_generation(&self) -> Option<SeqTraceGenerationStamp> {
        self.metadata.generation_stamp()
    }

    #[doc(hidden)]
    pub fn generation_stamp(&self) -> Option<SeqTraceGenerationStamp> {
        self.metadata.generation_stamp()
    }

    #[doc(hidden)]
    pub fn flags(&self) -> i64 {
        self.metadata.selected_flag_bits()
    }

    #[doc(hidden)]
    pub fn has_flag(&self, flag: SeqTraceFlag) -> bool {
        self.metadata.selected_flag(flag)
    }

    #[doc(hidden)]
    pub fn serial(&self) -> i64 {
        self.metadata.serial_curr
    }

    #[doc(hidden)]
    pub fn previous_serial(&self) -> i64 {
        self.metadata.serial_prev
    }

    #[doc(hidden)]
    pub fn from(&self) -> Option<&SeqTraceSender> {
        self.metadata.sender.as_ref()
    }

    /// Consume the token into its label and metadata.
    #[doc(hidden)]
    pub fn into_parts(self) -> (L, ResidentSeqTraceMetadata) {
        (self.label, self.metadata)
    }

    /// Consume the token into its metadata.
    #[doc(hidden)]
    pub fn into_metadata(self) -> ResidentSeqTraceMetadata {
        self.metadata
    }

    /// Build a deterministic selected wire token for cross-crate fixtures.
    #[doc(hidden)]
    pub fn fixture(
        label: L,
        serial_prev: i64,
        serial_curr: i64,
        sender: Option<SeqTraceSender>,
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

    /// Consume the exact wire roles without exposing the label graph.
    #[doc(hidden)]
    pub fn into_wire_parts(self, owner: Pid) -> (L, i64, i64, SeqTraceSender, i64) {
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_wire_parts(owner);
        (label, flags, serial, sender, last_count)
    }

    /// Consume the exact local receive-event roles.
    #[doc(hidden)]
    pub fn into_receive_event_parts(self) -> (L, i64, i64, Option<SeqTraceSender>, i64) {
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_receive_event_parts();
        (label, flags, serial, sender, last_count)
    }

    /// Consume the exact local SEND-event roles.
    #[doc(hidden)]
    pub fn try_into_send_event_parts(self) -> Result<(L, i64, i64, SeqTraceSender, i64), Self> {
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

impl OwnedSeqTraceToken {
    pub fn assert_owned_root_contract(&self) {
        let Self { label, metadata } = self;
        let _: &OwnedTerm = label;
        metadata.retain_scalar_contract();
    }
}

impl SelectedEtfSeqTraceToken {
    pub fn assert_recipe_contract(&self) {
        let _: &Arc<dreamvm_etf::SelectedEtfTermBuildRecipe> = &self.label;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitted_dist_spawn_header_and_reply_share_destination_reset() {
        let service = SeqTraceResetGeneration::new();
        let mut arguments = ResidentSeqTraceMetadata::new_unadmitted(
            7, 43, true, true, false, false, false, false, None,
        );
        arguments.admit_destination(&service);
        let header = arguments.selected_dist_spawn_header();
        let reply = header.selected_spawn_reply(SeqTraceSender::Node(erly_symbols::Atom::known(
            "receiver@host",
        )));
        let reply = reply.with_owned_label(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known("label"),
        ));
        assert!(arguments.is_current());
        assert!(header.is_current());
        assert!(reply.is_current());
        service.advance().expect("the original VM reset admits");
        assert!(!arguments.is_current());
        assert!(!header.is_current());
        assert!(!reply.is_current());
        assert_eq!(arguments.selected_serial_pair(), (7, 43));
        assert_eq!(header.selected_serial_pair(), (7, 42));
        let (_, _, serial, sender, previous) = reply.into_wire_parts(
            dreamvm_term::VmIdentityDomain::new()
                .mint_pid(1, 0)
                .expect("one local fallback identity"),
        );
        assert_eq!((previous, serial), (42, 43));
        assert!(matches!(sender, SeqTraceSender::Node(_)));
    }

    #[test]
    fn exhausted_generation_preserves_the_current_stamp() {
        let service = SeqTraceResetGeneration(Arc::new(AtomicU64::new(u64::MAX)));
        let stamp = service.stamp();
        assert!(service.advance().is_err());
        assert!(stamp.is_current());
    }
}
