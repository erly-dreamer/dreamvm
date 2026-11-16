//! In-VM identities with explicit local or external provenance.

pub use erly_symbols::NodeName;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use crate::{ExternalNodeLease, IdentityClassificationError, VmIdentityDomain};

#[derive(Clone)]
enum IdentityOrigin {
    Internal(VmIdentityDomain),
    External(ExternalNodeLease),
}

const _: () = {
    assert!(std::mem::size_of::<IdentityOrigin>() == 16);
    assert!(std::mem::align_of::<IdentityOrigin>() == 8);
    assert!(std::mem::size_of::<Pid>() == 24);
    assert!(std::mem::align_of::<Pid>() == 8);
    assert!(std::mem::size_of::<Port>() == 24);
    assert!(std::mem::align_of::<Port>() == 8);
    assert!(std::mem::size_of::<Ref>() == 40);
    assert!(std::mem::align_of::<Ref>() == 8);
};

impl IdentityOrigin {
    fn with_node_creation<R>(&self, f: impl FnOnce(&erly_symbols::Atom, u32) -> R) -> R {
        match self {
            Self::Internal(domain) => {
                domain.with_wire_identity(|wire| f(wire.atom(), wire.creation()))
            }
            Self::External(lease) => f(lease.node_atom(), lease.creation()),
        }
    }

    fn node_creation(&self) -> (erly_symbols::Atom, u32) {
        self.with_node_creation(|node, creation| (node.clone(), creation))
    }

    fn same_identity_space(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Internal(left), Self::Internal(right)) => left.same_vm(right),
            (Self::External(left), Self::External(right)) => left.same_lease(right),
            _ => false,
        }
    }

    /// Whether both origins name the same node incarnation on the wire.
    #[inline]
    fn wire_equivalent(&self, other: &Self) -> bool {
        self.same_identity_space(other)
            || self.with_node_creation(|left_node, left_creation| {
                other.with_node_creation(|right_node, right_creation| {
                    left_node == right_node && left_creation == right_creation
                })
            })
    }

    /// OTP term order of the node incarnation, before the numeric parts.
    #[inline]
    fn wire_order(&self, other: &Self) -> Ordering {
        if self.same_identity_space(other) {
            Ordering::Equal
        } else {
            self.with_node_creation(|left_node, left_creation| {
                other.with_node_creation(|right_node, right_creation| {
                    left_node
                        .cmp(right_node)
                        .then_with(|| left_creation.cmp(&right_creation))
                })
            })
        }
    }

    fn retained_in(&self, domain: &VmIdentityDomain) -> Result<Self, IdentityClassificationError> {
        match self {
            Self::Internal(_) => Ok(self.clone()),
            Self::External(lease) => Ok(Self::External(domain.retain_external_lease(lease)?)),
        }
    }

    fn local(&self, domain: &VmIdentityDomain) -> bool {
        matches!(
            self,
            Self::Internal(owner)
                if owner.same_vm(domain) && owner.accepts_local_identity()
        )
    }

    fn is_internal(&self) -> bool {
        matches!(self, Self::Internal(_))
    }

    fn internal_domain(&self) -> Option<&VmIdentityDomain> {
        match self {
            Self::Internal(domain) => Some(domain),
            Self::External(_) => None,
        }
    }
}

/// A process identity stored in a DREAM term.
///
/// Internal pids retain their source VM and follow its distribution identity.
/// External pids retain the exact node incarnation carried by their canonical
/// value.
#[derive(Clone)]
pub struct Pid {
    origin: IdentityOrigin,
    id: u32,
    serial: u32,
}

/// Opaque lifecycle-stable key for one exact VM-local process identity.
///
/// Private fields prevent membership keys from becoming a route back to VM
/// minting or node-lifecycle authority.
#[doc(hidden)]
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LocalPidIdentityKey {
    domain: VmIdentityDomain,
    id: u32,
    serial: u32,
}

impl Pid {
    /// Numeric process identifier.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// Numeric process serial.
    #[must_use]
    pub const fn serial(&self) -> u32 {
        self.serial
    }

    /// Current BEAM node atom represented by this identity.
    #[must_use]
    pub fn node_atom(&self) -> erly_symbols::Atom {
        self.origin.with_node_creation(|node, _| node.clone())
    }

    /// Current BEAM node creation represented by this identity.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.origin.with_node_creation(|_, creation| creation)
    }
    /// Whether this PID retains VM-local provenance.
    ///
    /// This does not grant access to the owning domain. Code that needs local
    /// authority must already hold a [`VmIdentityDomain`] and use
    /// [`Self::local_parts`] to validate this PID against it.
    #[must_use]
    pub fn is_internal(&self) -> bool {
        self.origin.is_internal()
    }

    /// Update `(id, serial)` in place when `other` shares the exact same
    /// identity origin, avoiding an atomic refcount RMW on the shared domain.
    #[doc(hidden)]
    #[inline]
    pub fn rebind_same_origin(&mut self, other: &Self) -> bool {
        if self.origin.same_identity_space(&other.origin) {
            self.id = other.id;
            self.serial = other.serial;
            true
        } else {
            false
        }
    }

    /// Update `(id, serial)` in place from a validated `LocalPid` word belonging
    /// to `domain`, avoiding an atomic refcount RMW on the shared domain.
    #[doc(hidden)]
    #[inline]
    pub fn rebind_internal_in_domain(
        &mut self,
        domain: &VmIdentityDomain,
        id: u32,
        serial: u32,
    ) -> bool {
        if id < (1 << 28)
            && matches!(&self.origin, IdentityOrigin::Internal(owner) if owner.same_vm(domain))
        {
            self.id = id;
            self.serial = serial;
            true
        } else {
            false
        }
    }

    /// Project a validated `LocalPid` word into a VM-local [`Pid`].
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn try_from_internal_domain(
        domain: &VmIdentityDomain,
        id: u32,
        serial: u32,
    ) -> Option<Self> {
        (id < (1 << 28)).then(|| Self::from_internal(domain.clone(), id, serial))
    }

    /// Return an opaque stable key when this is a VM-local pid.
    #[doc(hidden)]
    #[must_use]
    pub fn exact_local_identity_key(&self) -> Option<LocalPidIdentityKey> {
        let IdentityOrigin::Internal(domain) = &self.origin else {
            return None;
        };
        Some(LocalPidIdentityKey {
            domain: domain.clone(),
            id: self.id,
            serial: self.serial,
        })
    }

    /// Whether both PIDs are VM-local and name the exact same local identity
    /// in the same VM domain, without cloning the underlying domain `Arc`.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn same_exact_local_identity(&self, other: &Self) -> bool {
        match (&self.origin, &other.origin) {
            (IdentityOrigin::Internal(left), IdentityOrigin::Internal(right)) => {
                self.id == other.id && self.serial == other.serial && left.same_vm(right)
            }
            _ => false,
        }
    }

    /// Project this VM's stable init identity for observable fun metadata.
    ///
    /// The original local anchor retains its domain, so closures created before
    /// explicit boot observe the admitted init identity without changing their
    /// stored representation. External identities preserve their incarnation.
    #[doc(hidden)]
    #[must_use]
    pub fn init_process(&self) -> Self {
        match &self.origin {
            IdentityOrigin::Internal(domain) => domain.init_process_pid(),
            IdentityOrigin::External(_) => self.fun_creator_anchor(),
        }
    }

    /// Retain the original rootless domain anchor stored in local fun metadata.
    ///
    /// This reserved pair is not the observable init PID. Fun equality and
    /// descriptor validation continue to use the unchanged stored anchor.
    #[doc(hidden)]
    #[must_use]
    pub fn fun_creator_anchor(&self) -> Self {
        Self {
            origin: self.origin.clone(),
            id: 0,
            serial: 0,
        }
    }

    pub(crate) fn internal_domain(&self) -> Option<&VmIdentityDomain> {
        self.origin.internal_domain()
    }

    /// Retain this external value in `domain` without changing its provenance.
    ///
    /// Internal values preserve their source domain; the destination's normal
    /// authority check still rejects a foreign internal carrier.
    #[doc(hidden)]
    pub fn retained_in(
        &self,
        domain: &VmIdentityDomain,
    ) -> Result<Self, IdentityClassificationError> {
        Ok(Self {
            origin: self.origin.retained_in(domain)?,
            id: self.id,
            serial: self.serial,
        })
    }

    /// Mint a pid owned by `domain`.
    #[doc(hidden)]
    #[must_use]
    pub(crate) fn from_internal(domain: VmIdentityDomain, id: u32, serial: u32) -> Self {
        Self {
            origin: IdentityOrigin::Internal(domain),
            id,
            serial,
        }
    }

    /// Import a canonical pid whose source representation is unknown or
    /// external to the receiving VM.
    #[must_use]
    pub fn external(value: erly_symbols::Pid) -> Self {
        let lease = ExternalNodeLease::acquire_atom(value.node().clone(), value.creation());
        Self::external_with_lease(value, lease)
    }

    /// Import a pid while reusing a retained lease for the same node incarnation.
    #[doc(hidden)]
    #[must_use]
    pub fn external_with_lease(value: erly_symbols::Pid, lease: ExternalNodeLease) -> Self {
        assert!(
            lease.matches(value.node(), value.creation()),
            "an external pid lease must match its canonical node incarnation"
        );
        Self {
            origin: IdentityOrigin::External(lease),
            id: value.id(),
            serial: value.serial(),
        }
    }

    /// Project the current canonical BEAM value.
    #[must_use]
    pub fn to_erly(&self) -> erly_symbols::Pid {
        let (node, creation) = self.origin.node_creation();
        erly_symbols::Pid::new(node, self.id, self.serial, creation)
    }

    /// Borrow canonical pid fields without allocating an owned projection.
    #[doc(hidden)]
    pub fn with_erly_parts<R>(&self, f: impl FnOnce(&erly_symbols::Atom, u32, u32, u32) -> R) -> R {
        self.origin
            .with_node_creation(|node, creation| f(node, self.id, self.serial, creation))
    }

    /// Return compact local fields only when this pid belongs to `domain`.
    #[doc(hidden)]
    #[must_use]
    pub fn local_parts(&self, domain: &VmIdentityDomain) -> Option<(u32, u32)> {
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_pid_local_parts_call();
        self.origin.local(domain).then_some((self.id, self.serial))
    }

    /// Return storage fields from this VM even after routing has stopped.
    pub(crate) fn internal_parts_in_vm(&self, domain: &VmIdentityDomain) -> Option<(u32, u32)> {
        matches!(&self.origin, IdentityOrigin::Internal(origin) if origin.same_vm(domain))
            .then_some((self.id, self.serial))
    }

    /// Whether both carriers retain the exact same Internal PID identity.
    ///
    /// Wire-equivalent External carriers and separate Internal VM domains do
    /// not satisfy this proof, even when their node and numeric fields agree.
    /// This check does not clone an owner or consult routing liveness.
    #[doc(hidden)]
    #[must_use]
    pub fn same_internal_identity(&self, other: &Self) -> bool {
        self.id == other.id
            && self.serial == other.serial
            && matches!((&self.origin, &other.origin),
                (IdentityOrigin::Internal(left), IdentityOrigin::Internal(right))
                    if left.same_vm(right))
    }

    /// Project local fields while borrowing this VM's original runtime owner.
    /// The retained owner excludes identity terminalization for this borrow;
    /// PID directory death and movement still require their ordinary checks.
    #[doc(hidden)]
    #[must_use]
    pub fn local_parts_in_runtime(
        &self,
        domain: &VmIdentityDomain,
        owner: &crate::VmIdentityRuntimeOwner,
    ) -> Option<(u32, u32)> {
        (owner.belongs_to_vm(domain)
            && matches!(&self.origin, IdentityOrigin::Internal(origin) if origin.same_vm(domain)))
        .then_some((self.id, self.serial))
    }

    /// Whether this External pid retains `lease`.
    #[doc(hidden)]
    #[must_use]
    pub fn retains_external_lease(&self, lease: &ExternalNodeLease) -> bool {
        matches!(&self.origin, IdentityOrigin::External(held) if held.same_lease(lease))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn beam_heap_words(&self) -> u64 {
        if self.origin.is_internal() { 0 } else { 4 }
    }
}

impl fmt::Debug for Pid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Pid").field(&self.to_erly()).finish()
    }
}

impl fmt::Display for Pid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_erly_parts(|node, id, serial, _| write!(f, "<{node}.{id}.{serial}>"))
    }
}

impl PartialEq for Pid {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.serial == other.serial
            && self.origin.wire_equivalent(&other.origin)
    }
}

impl Eq for Pid {}

impl Hash for Pid {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.serial.hash(state);
        self.id.hash(state);
    }
}

impl Ord for Pid {
    fn cmp(&self, other: &Self) -> Ordering {
        self.serial
            .cmp(&other.serial)
            .then_with(|| self.id.cmp(&other.id))
            .then_with(|| self.origin.wire_order(&other.origin))
    }
}

impl PartialOrd for Pid {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The node-wide unique-reference counter.
///
/// `make_ref/0`, monitors, timers, and every other reference source draw from
/// this same space. Separate counters can mint byte-identical references when
/// node and creation fields are equal, so uniqueness is a node-level contract.
///
/// OTP mints refs from per-scheduler state (`erl_bif_unique.h`
/// `erts_sched_make_ref_in_array`). DREAM currently uses one process-wide
/// atomic so independently driven scheduler and native paths cannot collide.
/// `Relaxed` ordering is sufficient: uniqueness depends only on the atomic
/// modification order, not on publishing any accompanying memory.
///
/// Pinned OTP 29.0.5 increments the underlying 64-bit source without a
/// separate exhaustion branch, so it cycles only at mathematical exhaustion.
/// The stored value is the last issued counter, rather than the next counter.
/// That leaves `u64::MAX` available as the final identity while allowing the
/// next request to fail before wrapping back to zero. Reusing a live reference
/// identity would be unsound once magic-resource recovery keys allocations by
/// reference, so exhausting this effectively unreachable space is a fatal VM
/// invariant instead of a wrapping operation.
static REF_COUNTER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn try_next_ref_counter(counter: &core::sync::atomic::AtomicU64) -> Option<u64> {
    counter
        .fetch_update(
            core::sync::atomic::Ordering::Relaxed,
            core::sync::atomic::Ordering::Relaxed,
            |last| last.checked_add(1),
        )
        .ok()
        .map(|last| last + 1)
}

/// Draw the next node-wide reference counter value.
///
/// Returns a fresh `u64` shared across all ref spaces in the node. Callers
/// that need the OTP wire shape split it into id words with
/// [`ref_counter_words`].
///
/// # Panics
///
/// Panics if the counter has already issued `u64::MAX` (every representable
/// `u64` value has been drawn). As the module docs above explain, reusing a
/// live reference identity would be unsound once magic-resource recovery
/// keys allocations by reference, so this treats exhaustion of the
/// effectively unreachable `2^64`-value space as a fatal VM invariant rather
/// than wrapping back to a value already in use.
pub fn next_ref_counter() -> u64 {
    try_next_ref_counter(&REF_COUNTER)
        .expect("DREAM reference identity space exhausted before counter reuse")
}

const REF0_COUNTER_MASK: u32 = (1 << 18) - 1;
const REF1_THREAD_ID_MASK: u32 = (1 << 16) - 1;
const REF1_PID_MARKER: u32 = 1 << 16;
const REF1_MAGIC_MARKER: u32 = 1 << 17;
const REF1_COUNTER_MASK: u32 = !(REF1_THREAD_ID_MASK | REF1_PID_MARKER | REF1_MAGIC_MARKER);

/// Map a unique 64-bit counter to OTP's three ordinary-reference id words.
///
/// OTP 29's `erts_set_ref_numbers` shuffles the counter so the first word
/// contains only the low 18 bits, the second word contains counter bits 18
/// through 31, and the third word contains bits 32 through 63. The unused low
/// bits in word one are reserved for a scheduler/thread id and the two marker
/// bits distinguish pid and magic references.
///
/// DREAM's process-wide counter does not need a scheduler id for uniqueness,
/// so ordinary callers use zero in that field. The mapping remains injective
/// across the complete `u64` range.
///
/// OTP source: `erts/emulator/beam/erl_bif_unique.h::erts_set_ref_numbers`
/// and `erts/emulator/beam/erl_term.h::{REF_MASK,ERTS_REF_NUMBERS}`.
pub fn ref_counter_words(counter: u64) -> [u32; 3] {
    let low = counter as u32;
    [
        low & REF0_COUNTER_MASK,
        low & REF1_COUNTER_MASK,
        (counter >> 32) as u32,
    ]
}

/// Map a counter to OTP reference words and add its one-based thread id.
///
/// This is used by scheduler-owned timer references. OTP reserves the low 16
/// bits of word one for `ErtsSchedulerData::thr_id`; zero means no scheduler
/// stamp. The counter mapping remains unchanged and therefore remains unique.
pub fn ref_counter_words_with_thread_id(counter: u64, thread_id: u16) -> [u32; 3] {
    let mut words = ref_counter_words(counter);
    words[1] |= u32::from(thread_id);
    words
}

/// Map a counter to OTP magic-reference words.
///
/// Magic references use the ordinary counter mapping plus OTP's magic marker
/// in word one. DREAM uses this shape for compiled-object and Rustler resource
/// references while the opaque payload remains attached to the in-memory term.
pub fn magic_ref_counter_words(counter: u64) -> [u32; 3] {
    let mut words = ref_counter_words(counter);
    words[1] |= REF1_MAGIC_MARKER;
    words
}

/// A reference identity stored in a DREAM term.
#[derive(Clone)]
pub struct Ref {
    origin: IdentityOrigin,
    ids: [u32; erly_symbols::REF_MAX_IDS],
    len: u8,
}

/// Opaque lifecycle-stable key for one exact VM-local reference.
///
/// The fields are private so retaining this key never exposes the embedded VM
/// domain's minting or node-lifecycle authority.
#[doc(hidden)]
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LocalRefIdentityKey {
    domain: VmIdentityDomain,
    ids: [u32; erly_symbols::REF_MAX_IDS],
}

impl Ref {
    /// Current BEAM node atom represented by this identity.
    #[must_use]
    pub fn node_atom(&self) -> erly_symbols::Atom {
        self.origin.with_node_creation(|node, _| node.clone())
    }

    /// Current BEAM node creation represented by this identity.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.origin.with_node_creation(|_, creation| creation)
    }
    /// Whether this reference retains VM-local provenance.
    ///
    /// This is classification only. Validate against an explicitly held
    /// [`VmIdentityDomain`] before exercising local authority.
    #[must_use]
    pub fn is_internal(&self) -> bool {
        self.origin.is_internal()
    }

    /// Return an opaque stable key when this is a VM-local reference.
    ///
    /// The key supports cloning, equality, and hashing, but exposes no fields
    /// and therefore cannot be used to recover identity-domain authority.
    #[doc(hidden)]
    #[must_use]
    pub fn exact_local_identity_key(&self) -> Option<LocalRefIdentityKey> {
        let IdentityOrigin::Internal(domain) = &self.origin else {
            return None;
        };
        Some(LocalRefIdentityKey {
            domain: domain.clone(),
            ids: self.ids,
        })
    }

    /// Whether both references are VM-local and share the exact same normalized
    /// local identity in the same VM domain, without cloning the domain `Arc`.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn same_exact_local_identity(&self, other: &Self) -> bool {
        match (&self.origin, &other.origin) {
            (IdentityOrigin::Internal(left), IdentityOrigin::Internal(right)) => {
                self.ids == other.ids && left.same_vm(right)
            }
            _ => false,
        }
    }

    pub(crate) fn internal_domain(&self) -> Option<&VmIdentityDomain> {
        self.origin.internal_domain()
    }

    /// Retain this external value in `domain` without changing its provenance.
    ///
    /// Internal values preserve their source domain; the destination's normal
    /// authority check still rejects a foreign internal carrier.
    #[doc(hidden)]
    pub fn retained_in(
        &self,
        domain: &VmIdentityDomain,
    ) -> Result<Self, IdentityClassificationError> {
        Ok(Self {
            origin: self.origin.retained_in(domain)?,
            ids: self.ids,
            len: self.len,
        })
    }

    /// Mint a reference owned by `domain`.
    #[doc(hidden)]
    #[must_use]
    pub(crate) fn from_internal(domain: VmIdentityDomain, ids: &[u32]) -> Self {
        Self::from_parts(IdentityOrigin::Internal(domain), ids)
    }

    /// Import a canonical reference whose source representation is unknown or
    /// external to the receiving VM.
    #[must_use]
    pub fn external(value: erly_symbols::Ref) -> Self {
        let lease = ExternalNodeLease::acquire_atom(value.node().clone(), value.creation());
        Self::external_with_lease(value, lease)
    }

    /// Import a reference while reusing a retained lease for the same node incarnation.
    #[doc(hidden)]
    #[must_use]
    pub fn external_with_lease(value: erly_symbols::Ref, lease: ExternalNodeLease) -> Self {
        assert!(
            lease.matches(value.node(), value.creation()),
            "an external reference lease must match its canonical node incarnation"
        );
        Self::from_parts(IdentityOrigin::External(lease), value.ids())
    }

    fn from_parts(origin: IdentityOrigin, ids: &[u32]) -> Self {
        assert!(
            !ids.is_empty() && ids.len() <= erly_symbols::REF_MAX_IDS,
            "reference word count must be in 1..=5"
        );
        let mut stored = [0; erly_symbols::REF_MAX_IDS];
        stored[..ids.len()].copy_from_slice(ids);
        Self {
            origin,
            ids: stored,
            len: ids.len() as u8,
        }
    }

    /// The encoded reference words.
    #[must_use]
    pub fn ids(&self) -> &[u32] {
        &self.ids[..usize::from(self.len)]
    }

    /// Return the reference words as a fixed 3-word array (padded with zeros if shorter).
    #[doc(hidden)]
    #[must_use]
    pub fn words(&self) -> [u32; 3] {
        let mut words = [0u32; 3];
        let slice = self.ids();
        let copy_len = slice.len().min(3);
        words[..copy_len].copy_from_slice(&slice[..copy_len]);
        words
    }

    /// Create a candidate reference for built-in resource magic references before domain retention.
    #[doc(hidden)]
    #[must_use]
    pub fn placeholder_for_resource(candidate_words: [u32; 3]) -> Self {
        let erly = erly_symbols::Ref::new(
            erly_symbols::Atom::known("nonode@nohost"),
            0,
            &candidate_words,
        )
        .expect("valid candidate reference words");
        Self::external(erly)
    }

    /// Project the current canonical BEAM value.
    ///
    /// # Panics
    ///
    /// Panics if the stored word count falls outside `1..=REF_MAX_IDS`. Every
    /// `Ref` is built through the private `from_parts` constructor, which
    /// asserts that bound at construction time, so this is an internal
    /// storage invariant rather than a condition reachable through this
    /// method's own arguments (it takes none).
    #[must_use]
    pub fn to_erly(&self) -> erly_symbols::Ref {
        let (node, creation) = self.origin.node_creation();
        erly_symbols::Ref::new(node, creation, self.ids())
            .expect("DREAM reference storage preserves the canonical word bound")
    }

    /// Borrow canonical reference fields without allocating an owned projection.
    #[doc(hidden)]
    pub fn with_erly_parts<R>(&self, f: impl FnOnce(&erly_symbols::Atom, u32, &[u32]) -> R) -> R {
        self.origin
            .with_node_creation(|node, creation| f(node, creation, self.ids()))
    }

    /// Return encoded words only when this reference belongs to `domain`.
    #[doc(hidden)]
    #[must_use]
    pub fn local_parts(&self, domain: &VmIdentityDomain) -> Option<&[u32]> {
        self.origin.local(domain).then_some(self.ids())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn beam_heap_words(&self) -> u64 {
        if self.origin.is_internal() {
            if self.ids().len() == 5 { 4 } else { 3 }
        } else {
            4 + (self.ids().len() as u64 / 2)
        }
    }

    fn normalized_ids(&self) -> &[u32] {
        let len = self
            .ids()
            .iter()
            .rposition(|word| *word != 0)
            .map_or(0, |index| index + 1);
        &self.ids[..len]
    }
}

impl fmt::Debug for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Ref").field(&self.to_erly()).finish()
    }
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_erly_parts(|node, _, ids| {
            write!(f, "#Ref<{node}")?;
            for word in ids {
                write!(f, ".{word}")?;
            }
            f.write_str(">")
        })
    }
}

impl PartialEq for Ref {
    fn eq(&self, other: &Self) -> bool {
        self.normalized_ids() == other.normalized_ids()
            && self.origin.wire_equivalent(&other.origin)
    }
}

impl Eq for Ref {}

impl Hash for Ref {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.normalized_ids().hash(state);
    }
}

impl Ord for Ref {
    fn cmp(&self, other: &Self) -> Ordering {
        let origin_order = self.origin.wire_order(&other.origin);
        origin_order.then_with(|| {
            self.normalized_ids()
                .len()
                .cmp(&other.normalized_ids().len())
                .then_with(|| {
                    self.normalized_ids()
                        .iter()
                        .rev()
                        .cmp(other.normalized_ids().iter().rev())
                })
        })
    }
}

impl PartialOrd for Ref {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A port identity stored in a DREAM term.
#[derive(Clone)]
pub struct Port {
    origin: IdentityOrigin,
    id: u64,
}

impl Port {
    /// Numeric port identifier.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Current BEAM node atom represented by this identity.
    #[must_use]
    pub fn node_atom(&self) -> erly_symbols::Atom {
        self.origin.with_node_creation(|node, _| node.clone())
    }

    /// Current BEAM node creation represented by this identity.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.origin.with_node_creation(|_, creation| creation)
    }
    /// Whether this port retains VM-local provenance.
    ///
    /// This is classification only. Validate against an explicitly held
    /// [`VmIdentityDomain`] before exercising local authority.
    #[must_use]
    pub fn is_internal(&self) -> bool {
        self.origin.is_internal()
    }

    pub(crate) fn internal_domain(&self) -> Option<&VmIdentityDomain> {
        self.origin.internal_domain()
    }

    /// Retain this external value in `domain` without changing its provenance.
    ///
    /// Internal values preserve their source domain; the destination's normal
    /// authority check still rejects a foreign internal carrier.
    #[doc(hidden)]
    pub fn retained_in(
        &self,
        domain: &VmIdentityDomain,
    ) -> Result<Self, IdentityClassificationError> {
        Ok(Self {
            origin: self.origin.retained_in(domain)?,
            id: self.id,
        })
    }

    /// Mint a port owned by `domain`.
    #[doc(hidden)]
    #[must_use]
    pub(crate) fn from_internal(domain: VmIdentityDomain, id: u64) -> Self {
        Self {
            origin: IdentityOrigin::Internal(domain),
            id,
        }
    }

    /// Import a canonical port whose source representation is unknown or
    /// external to the receiving VM.
    #[must_use]
    pub fn external(value: erly_symbols::Port) -> Self {
        let lease = ExternalNodeLease::acquire_atom(value.node().clone(), value.creation());
        Self::external_with_lease(value, lease)
    }

    /// Import a port while reusing a retained lease for the same node incarnation.
    #[doc(hidden)]
    #[must_use]
    pub fn external_with_lease(value: erly_symbols::Port, lease: ExternalNodeLease) -> Self {
        assert!(
            lease.matches(value.node(), value.creation()),
            "an external port lease must match its canonical node incarnation"
        );
        Self {
            origin: IdentityOrigin::External(lease),
            id: value.id(),
        }
    }

    /// Project the current canonical BEAM value.
    #[must_use]
    pub fn to_erly(&self) -> erly_symbols::Port {
        let (node, creation) = self.origin.node_creation();
        erly_symbols::Port::new(node, self.id, creation)
    }

    /// Borrow canonical port fields without allocating an owned projection.
    #[doc(hidden)]
    pub fn with_erly_parts<R>(&self, f: impl FnOnce(&erly_symbols::Atom, u64, u32) -> R) -> R {
        self.origin
            .with_node_creation(|node, creation| f(node, self.id, creation))
    }

    /// Return the numeric key only when this port belongs to `domain`.
    #[doc(hidden)]
    #[must_use]
    pub fn local_parts(&self, domain: &VmIdentityDomain) -> Option<u64> {
        self.origin.local(domain).then_some(self.id)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn beam_heap_words(&self) -> u64 {
        if self.origin.is_internal() { 0 } else { 4 }
    }
}

impl fmt::Debug for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Port").field(&self.to_erly()).finish()
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_erly_parts(|node, id, _| write!(f, "#Port<{node}.{id}>"))
    }
}

impl PartialEq for Port {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.origin.wire_equivalent(&other.origin)
    }
}

impl Eq for Port {}

impl Hash for Port {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Ord for Port {
    fn cmp(&self, other: &Self) -> Ordering {
        let origin_order = self.origin.wire_order(&other.origin);
        origin_order.then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for Port {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeIdentityReservation, VmIdentityRuntimeOwner};
    use std::collections::hash_map::DefaultHasher;
    use std::collections::{HashMap, HashSet};
    use std::hash::Hasher;
    use std::sync::Arc;

    #[cfg(feature = "test-observability")]
    #[test]
    fn pid_local_parts_observation_counts_success_and_domain_refusal_only() {
        use crate::storage_access_observation::snapshot;

        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        let pid = domain.mint_pid(7, 2).unwrap();
        let before = snapshot().pid_local_parts_calls;
        assert_eq!(pid.local_parts(&domain), Some((7, 2)));
        assert_eq!(snapshot().pid_local_parts_calls, before + 1);
        assert_eq!(pid.local_parts(&foreign), None);
        assert_eq!(snapshot().pid_local_parts_calls, before + 2);
        assert_eq!(pid.local_parts_in_runtime(&domain, &owner), Some((7, 2)));
        assert_eq!(snapshot().pid_local_parts_calls, before + 2);
    }

    #[test]
    fn runtime_owner_local_projection_requires_exact_domain_and_preserves_terminal_fallback() {
        let domain = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        let foreign = VmIdentityDomain::new();
        let foreign_owner = VmIdentityRuntimeOwner::new(foreign.clone());
        let pid = domain.mint_pid(7, 2).unwrap();
        assert_eq!(pid.local_parts_in_runtime(&domain, &owner), Some((7, 2)));
        assert_eq!(pid.local_parts_in_runtime(&domain, &foreign_owner), None);
        assert_eq!(pid.local_parts_in_runtime(&foreign, &foreign_owner), None);
        assert_eq!(pid.local_parts(&domain), Some((7, 2)));
        drop(owner);
        assert_eq!(pid.local_parts(&domain), None);
        assert_eq!(pid.internal_parts_in_vm(&domain), Some((7, 2)));
        assert_eq!(pid.internal_parts_in_vm(&foreign), None);
        assert_eq!(pid.local_parts_in_runtime(&domain, &foreign_owner), None);
    }

    fn identity_hash(term: &impl std::hash::Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        term.hash(&mut hasher);
        hasher.finish()
    }

    fn activate(domain: &VmIdentityDomain, name: &str, creation: u32) {
        let token = domain.begin_distribution_incarnation().unwrap();
        let node = NodeName::parse(name).unwrap();
        let mut reservation = NodeIdentityReservation::exact(node, creation).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
    }

    #[test]
    #[allow(
        clippy::mutable_key_type,
        reason = "canonical identity hashing excludes mutable lifetime metadata, which this test verifies"
    )]
    fn identity_hashes_stay_stable_across_activation_and_mixed_origins() {
        let domain = VmIdentityDomain::new();
        let _owner = VmIdentityRuntimeOwner::new(domain.clone());
        let pid = domain.mint_pid(7, 2).unwrap();
        let port = domain.mint_port(9).unwrap();
        let reference = domain.mint_ref([11, 0, 0]).unwrap();
        let before = (
            identity_hash(&pid),
            identity_hash(&port),
            identity_hash(&reference),
        );
        let pid_lookup = HashMap::from([(pid.clone(), 0)]);
        let port_lookup = HashMap::from([(port.clone(), 1)]);
        let ref_lookup = HashMap::from([(reference.clone(), 2)]);

        activate(&domain, "hash-lifecycle@identity.test", 91);
        let after = (
            identity_hash(&pid),
            identity_hash(&port),
            identity_hash(&reference),
        );
        assert_eq!(before, after);
        assert_eq!(pid_lookup.get(&pid), Some(&0));
        assert_eq!(port_lookup.get(&port), Some(&1));
        assert_eq!(ref_lookup.get(&reference), Some(&2));

        let external_pid = Pid::external(pid.to_erly());
        let external_port = Port::external(port.to_erly());
        let external_ref = Ref::external(reference.to_erly());
        assert_eq!(pid, external_pid);
        assert_eq!(port, external_port);
        assert_eq!(reference, external_ref);
        assert_eq!(identity_hash(&pid), identity_hash(&external_pid));
        assert_eq!(identity_hash(&port), identity_hash(&external_port));
        assert_eq!(identity_hash(&reference), identity_hash(&external_ref));
    }

    #[test]
    fn two_domains_and_unequal_incarnations_intentionally_hash_collide() {
        let first = VmIdentityDomain::new();
        let second = VmIdentityDomain::new();
        let first_pid = first.mint_pid(5, 1).unwrap();
        let second_pid = second.mint_pid(5, 1).unwrap();
        assert_eq!(first_pid, second_pid);

        let stale = Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("peer@identity.test"),
            5,
            1,
            4,
        ));
        let newer = Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("peer@identity.test"),
            5,
            1,
            5,
        ));
        assert_ne!(stale, newer);
        assert_eq!(identity_hash(&stale), identity_hash(&newer));
    }

    #[test]
    fn local_reference_keys_normalize_trailing_zero_words_like_reference_equality() {
        let domain = VmIdentityDomain::new();
        let short = domain.mint_ref_words(&[17]).unwrap();
        let padded = domain.mint_ref_words(&[17, 0, 0]).unwrap();

        assert_eq!(short, padded);
        assert!(
            short.exact_local_identity_key() == padded.exact_local_identity_key(),
            "equal local references must produce the same routing key"
        );
    }

    fn counter_from_words(words: [u32; 3]) -> u64 {
        (u64::from(words[2]) << 32)
            | u64::from(words[1] & REF1_COUNTER_MASK)
            | u64::from(words[0] & REF0_COUNTER_MASK)
    }

    /// Pin OTP 29's exact bit shuffle at every meaningful boundary.
    #[test]
    fn ref_counter_words_match_otp_29_layout() {
        assert_eq!(ref_counter_words(0), [0, 0, 0]);
        assert_eq!(ref_counter_words(1), [1, 0, 0]);
        assert_eq!(ref_counter_words((1 << 18) - 1), [REF0_COUNTER_MASK, 0, 0]);
        assert_eq!(ref_counter_words(1 << 18), [0, 1 << 18, 0]);
        assert_eq!(
            ref_counter_words(u32::MAX as u64),
            [REF0_COUNTER_MASK, REF1_COUNTER_MASK, 0]
        );
        assert_eq!(ref_counter_words(1_u64 << 32), [0, 0, 1]);
        assert_eq!(
            ref_counter_words(u64::MAX),
            [REF0_COUNTER_MASK, REF1_COUNTER_MASK, u32::MAX]
        );
    }

    /// The OTP bit shuffle must preserve every counter bit and never collide.
    #[test]
    fn ref_counter_words_round_trip_boundaries() {
        let counters = [
            0,
            1,
            (1 << 18) - 1,
            1 << 18,
            (1 << 18) + 1,
            u32::MAX as u64,
            1_u64 << 32,
            (1_u64 << 32) + 1,
            u64::MAX - 1,
            u64::MAX,
        ];
        let mut seen = HashSet::new();
        for counter in counters {
            let words = ref_counter_words(counter);
            assert!(
                seen.insert(words),
                "duplicate words for {counter}: {words:?}"
            );
            assert_eq!(counter_from_words(words), counter);
        }
    }

    #[test]
    fn timer_thread_and_magic_markers_do_not_replace_counter_bits() {
        let counter = u64::MAX;
        let timer = ref_counter_words_with_thread_id(counter, u16::MAX);
        assert_eq!(timer[1] & REF1_THREAD_ID_MASK, u32::from(u16::MAX));
        assert_eq!(counter_from_words(timer), counter);

        let magic = magic_ref_counter_words(counter);
        assert_ne!(magic[1] & REF1_MAGIC_MARKER, 0);
        assert_eq!(counter_from_words(magic), counter);
    }

    #[test]
    fn first_ref_is_one_and_exhaustion_never_reuses_zero() {
        use core::sync::atomic::AtomicU64;

        let counter = AtomicU64::new(0);
        assert_eq!(try_next_ref_counter(&counter), Some(1));

        let exhausted = AtomicU64::new(u64::MAX);
        assert_eq!(try_next_ref_counter(&exhausted), None);
        assert_eq!(
            exhausted.load(core::sync::atomic::Ordering::Relaxed),
            u64::MAX
        );
    }

    /// `next_ref_counter` is the single node-wide source: successive draws are
    /// strictly increasing and never repeat. (The cross-space collision
    /// regression lives in `dreamvm-bif-erlang`, where all three minting
    /// surfaces are reachable; this pins the shared source in isolation.)
    #[test]
    fn next_ref_counter_is_strictly_increasing_and_unique() {
        let mut seen = HashSet::new();
        let mut prev = next_ref_counter();
        assert!(seen.insert(prev));
        for _ in 0..10_000 {
            let n = next_ref_counter();
            assert!(n > prev, "next_ref_counter not increasing: {n} <= {prev}");
            assert!(seen.insert(n), "next_ref_counter repeated value {n}");
            prev = n;
        }
    }

    #[test]
    fn concurrent_ref_counter_draws_are_unique_and_nonreusing() {
        use core::sync::atomic::AtomicU64;

        const THREADS: usize = 8;
        const PER_THREAD: usize = 4_096;

        let counter = Arc::new(AtomicU64::new(0));
        let drawers = (0..THREADS)
            .map(|_| {
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || {
                    (0..PER_THREAD)
                        .map(|_| {
                            try_next_ref_counter(&counter)
                                .expect("the bounded test counter cannot exhaust")
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();

        let mut issued = drawers
            .into_iter()
            .flat_map(|thread| thread.join().expect("reference-counter drawer"))
            .collect::<Vec<_>>();
        issued.sort_unstable();

        assert_eq!(issued.len(), THREADS * PER_THREAD);
        assert_eq!(issued.first(), Some(&1));
        assert_eq!(issued.last(), Some(&((THREADS * PER_THREAD) as u64)));
        assert!(
            issued.windows(2).all(|pair| pair[0] + 1 == pair[1]),
            "concurrent draws must cover one gap-free, nonreusing sequence"
        );
    }

    #[test]
    fn ref_counter_fails_before_reusing_an_identity() {
        use core::sync::atomic::AtomicU64;

        let counter = Arc::new(AtomicU64::new(u64::MAX - 1));
        let contenders = (0..8)
            .map(|_| {
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || try_next_ref_counter(&counter))
            })
            .collect::<Vec<_>>();
        let outcomes = contenders
            .into_iter()
            .map(|thread| thread.join().expect("reference-counter contender"))
            .collect::<Vec<_>>();

        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == Some(u64::MAX))
                .count(),
            1,
            "exactly one contender may issue the final identity"
        );
        assert_eq!(
            outcomes.iter().filter(|outcome| outcome.is_none()).count(),
            7,
            "all later contenders must observe exhaustion"
        );
        assert_eq!(
            counter.load(core::sync::atomic::Ordering::Relaxed),
            u64::MAX,
            "exhaustion must leave the final issued identity installed"
        );
    }
}
