//! VM-qualified table directory for selected ETS execution.
//!
//! This directory owns only canonical identity and table metadata. Process
//! words are decoded before entry, and table objects retain only typed scalar
//! identities plus term-owned persistent roots.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use std::time::Instant;

use dreamvm_alloc::{AccountingContext, AllocationCategory};
use dreamvm_term::{
    BinaryRefcInfo, MagicPayload, OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
    OwnedTermRolePath, OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, Pid, Ref, ResidentEtsHashSnapshot,
    ResidentEtsHashSnapshotStep, ResidentEtsObjectCursor, VmIdentityDomain, VmIdentityError,
    exact_hash_atom_tuple3,
};
use erly_symbols::Atom;

use crate::{
    AccessMode, ResidentEtsHashTable, ResidentEtsOrderedTable, TableId, TableType,
    WriteConcurrency, effective_write_concurrency,
};

const MAGIC_MARKER: u32 = 1 << 17;
const TID_LOW_MASK: u64 = (1 << 18) - 1;
const MAX_TID_SEQUENCE: u64 = (1 << 50) - 1;

#[derive(Debug)]
struct ResidentEtsTidPayload {
    table: TableId,
}

/// One live selected ETS anonymous-table handle.
#[derive(Clone)]
pub struct ResidentEtsTid {
    table: TableId,
    identity: Ref,
    payload: MagicPayload,
}

impl fmt::Debug for ResidentEtsTid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResidentEtsTid")
            .field("table", &self.table)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl ResidentEtsTid {
    /// Internal table identity carried by this handle.
    #[must_use]
    pub const fn table(&self) -> TableId {
        self.table
    }

    /// Canonical magic-reference identity to install in a process RegionSet.
    #[must_use]
    pub fn identity(&self) -> &Ref {
        &self.identity
    }

    /// Clone the private ETS marker retained by the resident magic reference.
    #[must_use]
    pub fn payload(&self) -> MagicPayload {
        self.payload.clone()
    }
}

/// Public handle shape returned by `ets:new/2` and table enumeration.
#[derive(Clone, Debug)]
pub enum ResidentEtsPublicHandle {
    /// A named table is addressed by its canonical atom.
    Named(Atom),
    /// An unnamed table is addressed by its payload-bearing reference.
    Anonymous(ResidentEtsTid),
}

/// One exact selected owner-exit transfer prepared after table ownership moved.
#[must_use = "an ETS owner transfer must be published or retired"]
pub struct ResidentEtsOwnerTransfer {
    recipient: Pid,
    handle: ResidentEtsPublicHandle,
    previous_owner: Pid,
    data: OwnedTerm,
}

impl ResidentEtsOwnerTransfer {
    /// Exact live heir which owns both the table and transfer publication.
    #[must_use]
    pub fn recipient(&self) -> &Pid {
        &self.recipient
    }

    /// Recover the recipient and every semantic message field.
    pub fn into_parts(self) -> (Pid, ResidentEtsPublicHandle, Pid, OwnedTerm) {
        (self.recipient, self.handle, self.previous_owner, self.data)
    }
}

/// Captured original recipient ingress for an already accepted table transfer.
/// Publication runs after resident and registry loans end, including source exit.
#[doc(hidden)]
pub trait ResidentEtsOwnerTransferPublisher: Send + Sync {
    /// Publish or independently retire the exact accepted notification source.
    ///
    /// # Errors
    /// Returns the first contained publication or retirement panic.
    fn publish(&self, transfer: ResidentEtsOwnerTransfer) -> std::thread::Result<()>;
}

/// Original table, caller, recipient and gift retained before ownership changes.
#[doc(hidden)]
pub struct ResidentEtsPreparedGiveAway {
    table: Arc<ResidentEtsTable>,
    locator: Option<Atom>,
    caller: Pid,
    recipient: Pid,
    handle: ResidentEtsPublicHandle,
    gift: Option<OwnedTerm>,
    committed: bool,
}

impl ResidentEtsPreparedGiveAway {
    /// Original recipient whose canonical liveness must qualify the commit.
    pub fn recipient(&self) -> &Pid {
        &self.recipient
    }
    /// Whether the complete qualified gift graph has been detached.
    pub fn has_gift(&self) -> bool {
        self.gift.is_some()
    }
    /// Install the original detached gift without changing table ownership.
    ///
    /// # Errors
    /// Returns the unchanged graph if this receipt already holds a gift.
    pub fn install_gift(&mut self, gift: OwnedTerm) -> Result<(), OwnedTerm> {
        if self.gift.is_some() || self.committed {
            return Err(gift);
        }
        self.gift = Some(gift);
        Ok(())
    }
    /// Retire the gift and table independently outside runtime loans.
    pub fn retire(mut self) -> [std::thread::Result<()>; 2] {
        [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.gift.take()))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.table))),
        ]
    }
}

/// Complete selected ETS directory settlement for one process exit.
#[must_use = "owner-exit transfers and removed tables must be settled"]
pub struct ResidentEtsOwnerExitBatch {
    transfers: Vec<ResidentEtsOwnerTransfer>,
    retired: Vec<Arc<ResidentEtsTable>>,
}

impl ResidentEtsOwnerExitBatch {
    /// Recover transfer publications and exact removed table owners.
    #[must_use]
    pub fn into_parts(self) -> (Vec<ResidentEtsOwnerTransfer>, Vec<Arc<ResidentEtsTable>>) {
        (self.transfers, self.retired)
    }
}

/// Immutable, generation-qualified view of every live selected table handle.
#[must_use = "an ETS directory snapshot must be consumed or retired"]
pub struct ResidentEtsDirectorySnapshot {
    generation: u64,
    entries: Box<[(TableId, ResidentEtsPublicHandle)]>,
}

impl ResidentEtsDirectorySnapshot {
    /// Directory generation frozen with this handle cohort.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of handles in the frozen directory.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the frozen directory is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Internal nonreused identity at one admitted live-directory ordinal.
    #[must_use]
    pub fn table_id(&self, ordinal: usize) -> Option<TableId> {
        self.entries.get(ordinal).map(|(id, _)| *id)
    }

    /// Borrow one handle in deterministic table-creation order.
    #[must_use]
    pub fn handle(&self, ordinal: usize) -> Option<&ResidentEtsPublicHandle> {
        self.entries.get(ordinal).map(|(_, handle)| handle)
    }
}

/// Why a selected directory snapshot could not be frozen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsDirectorySnapshotFailure {
    /// Exact handle storage could not be reserved before observation.
    Allocation,
}

/// Plain host-facing observation of one live table.
pub struct ResidentEtsHostTableInfo {
    /// Current owner at the time this row was copied.
    pub owner: Pid,
    /// Creation or current table name.
    pub name: Atom,
    /// Logical table kind.
    pub table_type: TableType,
    /// Number of objects in the observed immutable version.
    pub object_count: usize,
}

/// Why a panic-safe host table snapshot was omitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsTryHostSnapshotFailure {
    /// A directory, metadata, or table publication lock was unavailable.
    Busy,
    /// Exact host-only result storage could not be reserved.
    Allocation,
    /// The crashdump's caller-supplied deadline elapsed.
    Deadline,
}

/// One item accepted by OTP 29.0.5 `ets:info/2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsInfoItem {
    /// Refcounted binary roots retained by table objects.
    Binary,
    /// Compressed-storage creation flag.
    Compressed,
    /// Decentralized-counter creation flag.
    DecentralizedCounters,
    /// Whether any process currently fixes the table.
    Fixed,
    /// Current heir pid or `none`.
    Heir,
    /// Anonymous magic-reference table identity.
    Id,
    /// One-based tuple key position.
    Keypos,
    /// Implementation-owned table footprint in words.
    Memory,
    /// Creation or current table name.
    Name,
    /// Whether the name is a public table locator.
    NamedTable,
    /// VM node hosting the table.
    Node,
    /// Current table owner.
    Owner,
    /// Read/write access policy.
    Protection,
    /// Read-concurrency creation flag.
    ReadConcurrency,
    /// Legacy wall-clock fixation detail.
    SafeFixed,
    /// Monotonic fixation detail.
    SafeFixedMonotonicTime,
    /// Number of retained objects.
    Size,
    /// Backend-owned internal statistics.
    Stats,
    /// Logical table kind.
    Type,
    /// Effective write-concurrency setting.
    WriteConcurrency,
}

impl ResidentEtsInfoItem {
    /// Parse exactly the item atoms accepted by the pinned OTP runtime.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "binary" => Self::Binary,
            "compressed" => Self::Compressed,
            "decentralized_counters" => Self::DecentralizedCounters,
            "fixed" => Self::Fixed,
            "heir" => Self::Heir,
            "id" => Self::Id,
            "keypos" => Self::Keypos,
            "memory" => Self::Memory,
            "name" => Self::Name,
            "named_table" => Self::NamedTable,
            "node" => Self::Node,
            "owner" => Self::Owner,
            "protection" => Self::Protection,
            "read_concurrency" => Self::ReadConcurrency,
            "safe_fixed" => Self::SafeFixed,
            "safe_fixed_monotonic_time" => Self::SafeFixedMonotonicTime,
            "size" => Self::Size,
            "stats" => Self::Stats,
            "type" => Self::Type,
            "write_concurrency" => Self::WriteConcurrency,
            _ => return None,
        })
    }
}

/// Scalar or identity value frozen by one selected `ets:info/2` read.
#[must_use = "an ETS info value must be built or retired"]
pub enum ResidentEtsInfoValue {
    /// Ordered metadata fields returned by the complete info query.
    Fields(Vec<(Atom, ResidentEtsInfoValue)>),
    /// Canonical atom result.
    Atom(Atom),
    /// Canonical boolean result.
    Boolean(bool),
    /// Non-negative integer result.
    Unsigned(u64),
    /// Canonical process identity.
    Pid(Pid),
    /// Anonymous payload-bearing table identity.
    Tid(ResidentEtsTid),
    /// Effective write-concurrency setting.
    WriteConcurrency(WriteConcurrency),
    /// OTP-shaped internal hash statistics fields.
    Statistics(ResidentEtsInfoStatistics),
}

/// Internal backend geometry returned by selected `ets:info(T, stats)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResidentEtsInfoStatistics {
    /// Number of live key buckets.
    pub active_slots: usize,
    /// Mean retained-object count per key bucket.
    pub average: f64,
    /// Population deviation of objects per key bucket.
    pub real_deviation: f64,
    /// OTP-compatible expected deviation field.
    pub expected_deviation: f64,
    /// Minimum object count in a live bucket.
    pub minimum: usize,
    /// Maximum object count in a live bucket.
    pub maximum: usize,
    /// Retained fixation tombstones. The selected owner has no producer yet.
    pub kept_items: usize,
    /// Number of storage publication locks represented by this owner.
    pub locks: usize,
}

/// Immutable metadata and scalar observation of one exact live table.
#[must_use = "an ETS info snapshot must be built or retired"]
pub struct ResidentEtsInfoSnapshot {
    /// Exact requested item.
    pub item: ResidentEtsInfoItem,
    /// Frozen value for a non-traversal item.
    pub value: Option<ResidentEtsInfoValue>,
}

// Keep the frozen traversal state inline. Boxing introduces another allocation
// refusal when admitting a cursor without changing its retained table owners.
#[allow(clippy::large_enum_variant)]
enum ResidentEtsBinaryInfoSource {
    Hash(ResidentEtsHashSnapshot),
    Ordered(crate::ResidentEtsOrderedSnapshotCursor),
}

// Preserve the same allocation-free transfer of an already admitted cursor
// into whole-table or selected-key binary observation.
#[allow(clippy::large_enum_variant)]
enum ResidentEtsBinaryInfoObjects {
    Table(ResidentEtsBinaryInfoSource),
    HashKey(ResidentEtsObjectCursor),
    OrderedKey(crate::ResidentEtsOrderedObjectCursor),
    Empty,
}

// Keep the source in its admitted cursor instead of adding a fallible phase
// allocation. The cursor is retained by the existing cold ETS receipt.
#[allow(clippy::large_enum_variant)]
enum ResidentEtsRawKeySource {
    Hash(dreamvm_term::ResidentEtsHashKeyCursor),
    Ordered(crate::ResidentEtsOrderedSnapshotCursor),
    Neighbor(crate::selected_ordered_store::ResidentEtsOrderedNeighborCursor),
}

/// One immutable, work-bounded traversal of table keys in backend order.
///
/// A bag may yield its key more than once. The resident caller performs exact
/// comparison and skips equal keys when implementing `raw_next/2`.
#[must_use = "an ETS key cursor must be advanced or retired"]
pub struct ResidentEtsRawKeyCursor {
    source: ResidentEtsRawKeySource,
    keypos: usize,
    // A failed key projection must not consume this object on retry.
    pending: Option<OwnedTerm>,
}

/// Why one selected key traversal could not advance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsRawKeyRejection {
    /// The immutable snapshot or key projection could not allocate.
    Allocation,
    /// The retained object does not satisfy its table tuple contract.
    Projection,
}

/// One call-local immutable slot traversal in the selected backend topology.
#[must_use = "the slot cursor retains its exact table version"]
#[allow(
    clippy::large_enum_variant,
    reason = "the cursor retains its admitted hash traversal without another allocation"
)]
pub enum ResidentEtsSlotCursor {
    /// One of the canonical hash head's sixteen physical slots.
    Hash(dreamvm_term::ResidentEtsHashSlotCursor),
    /// Singleton ordered nodes selected by their retained physical subtree ranks.
    #[cfg(feature = "ordered-slot-rank")]
    OrderedRank(crate::ResidentEtsOrderedSlotCursor),
    /// One zero-based ordered node rank.
    Ordered {
        /// Exact ordered source publication.
        cursor: crate::ResidentEtsOrderedSnapshotCursor,
        /// Nodes remaining before the requested rank.
        skip: usize,
        /// Whether the requested object was already emitted.
        emitted: bool,
    },
}

impl ResidentEtsSlotCursor {
    /// Advance bounded source work without observing a later publication.
    ///
    /// # Errors
    /// Refuses typed source projection without consuming that object.
    pub fn advance(
        &mut self,
        budget: usize,
    ) -> Result<dreamvm_term::ResidentEtsHashSlotStep, (ResidentEtsRawKeyRejection, usize)> {
        use dreamvm_term::ResidentEtsHashSlotStep as Step;
        match self {
            #[cfg(feature = "ordered-slot-rank")]
            Self::OrderedRank(cursor) => cursor.advance(budget).map_err(|(reason, work)| {
                (
                    if reason == crate::ResidentEtsOrderedRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    },
                    work,
                )
            }),
            Self::Hash(cursor) => cursor.advance(budget).map_err(|failure| {
                if failure.rejection == dreamvm_term::ResidentEtsSetStoreRejection::Allocation {
                    (ResidentEtsRawKeyRejection::Allocation, failure.work)
                } else {
                    (ResidentEtsRawKeyRejection::Projection, failure.work)
                }
            }),
            Self::Ordered {
                cursor,
                skip,
                emitted,
            } => {
                if *emitted {
                    return Ok(Step::End { work: 0 });
                }
                for index in 0..budget {
                    let object = cursor
                        .next()
                        .map_err(|reason| {
                            if reason == crate::ResidentEtsOrderedRejection::Allocation {
                                (ResidentEtsRawKeyRejection::Allocation, index + 1)
                            } else {
                                (ResidentEtsRawKeyRejection::Projection, index + 1)
                            }
                        })?
                        .ok_or((ResidentEtsRawKeyRejection::Projection, index + 1))?;
                    if *skip != 0 {
                        *skip -= 1;
                        continue;
                    }
                    *emitted = true;
                    return Ok(Step::Object {
                        object,
                        work: index + 1,
                    });
                }
                Ok(Step::Pending { work: budget })
            }
        }
    }
}

/// Objects belonging to one selected key in the same immutable navigation version.
#[must_use = "the selected bucket retains its immutable source"]
pub enum ResidentEtsRawLookupCursor {
    /// Exact hash bucket, including bag multiplicity.
    Hash(ResidentEtsObjectCursor),
    /// Exact ordered node object vector.
    Ordered(crate::ResidentEtsOrderedObjectCursor),
}

impl ResidentEtsRawLookupCursor {
    /// Number of retained objects.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Hash(cursor) => cursor.len(),
            Self::Ordered(cursor) => cursor.len(),
        }
    }

    /// Whether the selected bucket is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Advance one object without observing a newer table version.
    ///
    /// # Errors
    /// Retains the selected object on source projection refusal.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<OwnedTerm>, ResidentEtsRawKeyRejection> {
        match self {
            Self::Hash(cursor) => cursor.next().map_err(|reason| match reason {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsRawKeyRejection::Allocation
                }
                _ => ResidentEtsRawKeyRejection::Projection,
            }),
            Self::Ordered(cursor) => Ok(cursor.next()),
        }
    }
}

impl ResidentEtsRawKeyCursor {
    /// Whether the retained ordered search has selected its physical neighbor.
    #[must_use]
    pub fn ordered_neighbor_ready(&self) -> bool {
        matches!(&self.source, ResidentEtsRawKeySource::Neighbor(cursor) if cursor.ready())
    }

    /// Whether the next ordered search step needs an upper semantic comparison.
    #[must_use]
    pub fn ordered_neighbor_needs_comparison(&self) -> bool {
        match &self.source {
            ResidentEtsRawKeySource::Neighbor(cursor) => cursor.needs_comparison(),
            _ => true,
        }
    }

    /// Advance one retained ordered search or physical subtree edge.
    pub fn advance_ordered_neighbor(&mut self, order: std::cmp::Ordering) {
        if let ResidentEtsRawKeySource::Neighbor(cursor) = &mut self.source {
            cursor.advance(order);
        }
    }

    /// Freeze the current canonical key and its objects from one cursor version.
    ///
    /// # Errors
    /// Refusal preserves the current seat and traversal state.
    pub fn selected_lookup(
        &self,
    ) -> Result<(OwnedTerm, ResidentEtsRawLookupCursor), ResidentEtsRawKeyRejection> {
        match &self.source {
            ResidentEtsRawKeySource::Hash(cursor) => cursor
                .current_key_objects()
                .map(|(key, objects)| (key, ResidentEtsRawLookupCursor::Hash(objects)))
                .map_err(|reason| match reason {
                    dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                        ResidentEtsRawKeyRejection::Allocation
                    }
                    _ => ResidentEtsRawKeyRejection::Projection,
                }),
            ResidentEtsRawKeySource::Neighbor(cursor) => {
                let key = cursor
                    .candidate()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let objects = cursor
                    .current_objects()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                Ok((key, ResidentEtsRawLookupCursor::Ordered(objects)))
            }
            ResidentEtsRawKeySource::Ordered(cursor) => {
                let objects = cursor
                    .current_objects()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let mut probe = cursor
                    .current_objects()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let object = probe.next().ok_or(ResidentEtsRawKeyRejection::Projection)?;
                let path = OwnedTermRolePath::root()
                    .tuple_field(self.keypos - 1)
                    .map_err(|_| ResidentEtsRawKeyRejection::Allocation)?;
                let roles = object
                    .select_same_backing_roles(Box::new([path]))
                    .map_err(|failure| match failure.rejection {
                        dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                            ResidentEtsRawKeyRejection::Allocation
                        }
                        _ => ResidentEtsRawKeyRejection::Projection,
                    })?
                    .into_roles();
                let key = roles
                    .into_iter()
                    .next()
                    .ok_or(ResidentEtsRawKeyRejection::Projection)?;
                Ok((key, ResidentEtsRawLookupCursor::Ordered(objects)))
            }
        }
    }

    /// Advance one canonical key seat, retaining deleted-anchor qualification.
    /// `live = false` validates a navigation anchor but is never a returned row.
    ///
    /// # Errors
    /// Returns source admission or projection refusal without consuming that key.
    ///
    /// # Panics
    /// Panics if the hash branch reaches the ordered-only projection path.
    pub fn next_with_liveness(
        &mut self,
    ) -> Result<Option<(OwnedTerm, bool)>, ResidentEtsRawKeyRejection> {
        if let ResidentEtsRawKeySource::Hash(keys) = &mut self.source {
            return keys.next().map_err(|reason| match reason {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsRawKeyRejection::Allocation
                }
                _ => ResidentEtsRawKeyRejection::Projection,
            });
        }
        if let ResidentEtsRawKeySource::Neighbor(cursor) = &self.source {
            return Ok(cursor.candidate().map(|key| (key, true)));
        }
        let path = OwnedTermRolePath::root()
            .tuple_field(self.keypos - 1)
            .map_err(|_| ResidentEtsRawKeyRejection::Allocation)?;
        let object = match self.pending.take() {
            Some(object) => Some(object),
            None => match &mut self.source {
                ResidentEtsRawKeySource::Hash(_) => {
                    unreachable!("hash key seats were handled above")
                }
                ResidentEtsRawKeySource::Neighbor(_) => {
                    unreachable!("neighbor seats handled above")
                }
                ResidentEtsRawKeySource::Ordered(rows) => rows.next().map_err(|reason| {
                    if reason == crate::ResidentEtsOrderedRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    }
                })?,
            },
        };
        let Some(object) = object else {
            return Ok(None);
        };
        let roles = match object.select_same_backing_roles(Box::new([path])) {
            Ok(selection) => selection.into_roles(),
            Err(failure) => {
                self.pending = Some(failure.source);
                return Err(match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        ResidentEtsRawKeyRejection::Allocation
                    }
                    _ => ResidentEtsRawKeyRejection::Projection,
                });
            }
        };
        roles
            .into_iter()
            .next()
            .ok_or(ResidentEtsRawKeyRejection::Projection)
            .map(|key| Some((key, true)))
    }
}

/// The two atom-tuple keys read by the scheduler from OTP's `ac_tab`.
///
/// Names are already detached canonical atoms. This host query does not
/// intern or construct a process term.
pub enum ResidentAcTabHostKey {
    /// `{application_master, Application}`.
    ApplicationMaster(Atom),
    /// `{env, Application, Key}`.
    Environment {
        /// Application whose environment is queried.
        application: Atom,
        /// Environment entry name.
        key: Atom,
    },
}

/// One immutable `ac_tab` read. Each advance examines at most one table row
/// or one semantic key event, regardless of table size.
#[must_use = "an ac_tab query must advance or retire"]
pub struct ResidentAcTabHostQuery {
    rows: ResidentEtsBinaryInfoSource,
    atoms: [Option<Atom>; 3],
    atom_count: usize,
    keypos: usize,
    current: Option<(OwnedTerm, OwnedTermVisitCursor, ResidentAcTabKeyMatch)>,
    terminal: bool,
}

/// Result of one bounded host read from OTP's application-controller table.
pub enum ResidentAcTabHostQueryStep {
    /// More immutable table or key work remains.
    Pending,
    /// An exact key was found. The row's second field is independently owned
    /// when present; a one-field row still establishes key presence.
    Found {
        /// Independently owned second field from the matching row.
        value: Option<OwnedTerm>,
    },
    /// The complete immutable table has no exact key.
    Missing,
}

/// Typed refusal to begin or advance one host table read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentAcTabHostQueryRejection {
    /// The named table is private to another process.
    AccessDenied,
    /// Host-only cursor or projection storage could not grow.
    Allocation,
    /// An immutable table or owned-term invariant failed.
    Projection,
    /// A completed query cannot advance again.
    Terminal,
}

struct ResidentAcTabKeyMatch {
    position: usize,
    matched: bool,
    atoms: [Option<Atom>; 3],
    len: usize,
}

impl OwnedTermBoundedVisitor for ResidentAcTabKeyMatch {
    type Error = core::convert::Infallible;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        let valid = if self.position == 0 {
            matches!(event, OwnedTermBoundedVisitEvent::BeginTuple { arity } if arity == self.len)
        } else if self.position <= self.len {
            matches!(event, OwnedTermBoundedVisitEvent::Atom(atom)
                if self.atoms[self.position - 1].as_ref() == Some(&atom))
        } else {
            self.position == self.len + 1 && matches!(event, OwnedTermBoundedVisitEvent::End)
        };
        self.matched &= valid;
        self.position += 1;
        Ok(())
    }
}

impl ResidentAcTabHostQuery {
    /// Inspect at most one table row or one semantic key event.
    ///
    /// An immutable table snapshot retains the exact publication throughout
    /// every pending step. A mismatched key is discarded without inspecting
    /// its value. The matching value is selected from the same owned row and
    /// never exposes a table or process root to the caller.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` after the query completes, `Allocation` when traversal
    /// or role-selection storage is refused, or `Projection` if the frozen row
    /// or semantic cursor cannot satisfy the query's projection contract.
    ///
    /// # Panics
    ///
    /// Panics if the internal pending-row state is absent after its admission.
    pub fn advance(
        &mut self,
    ) -> Result<ResidentAcTabHostQueryStep, ResidentAcTabHostQueryRejection> {
        if self.terminal {
            return Err(ResidentAcTabHostQueryRejection::Terminal);
        }
        if self.current.is_none() {
            let object = match &mut self.rows {
                ResidentEtsBinaryInfoSource::Hash(rows) => match rows.advance(1) {
                    Ok(ResidentEtsHashSnapshotStep::Object { object, .. }) => Some(object),
                    Ok(ResidentEtsHashSnapshotStep::End { .. }) => None,
                    Ok(ResidentEtsHashSnapshotStep::Pending { .. }) => {
                        return Ok(ResidentAcTabHostQueryStep::Pending);
                    }
                    Err(failure)
                        if failure.rejection
                            == dreamvm_term::ResidentEtsSetStoreRejection::Allocation =>
                    {
                        return Err(ResidentAcTabHostQueryRejection::Allocation);
                    }
                    Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
                },
                ResidentEtsBinaryInfoSource::Ordered(rows) => {
                    rows.next().map_err(|error| match error {
                        crate::ResidentEtsOrderedRejection::Allocation => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?
                }
            };
            let Some(object) = object else {
                self.terminal = true;
                return Ok(ResidentAcTabHostQueryStep::Missing);
            };
            let path = OwnedTermRolePath::root()
                .tuple_field(
                    self.keypos
                        .checked_sub(1)
                        .ok_or(ResidentAcTabHostQueryRejection::Projection)?,
                )
                .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
            let key = object
                .clone()
                .select_same_backing_roles(Box::new([path]))
                .map_err(|failure| match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        ResidentAcTabHostQueryRejection::Allocation
                    }
                    _ => ResidentAcTabHostQueryRejection::Projection,
                })?
                .into_roles()
                .pop()
                .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
            self.current = Some((
                object,
                OwnedTermVisitCursor::new_for_diagnostic_observation(key),
                ResidentAcTabKeyMatch {
                    position: 0,
                    matched: true,
                    atoms: self.atoms.clone(),
                    len: self.atom_count,
                },
            ));
            return Ok(ResidentAcTabHostQueryStep::Pending);
        }

        let (_, key, matcher) = self.current.as_mut().expect("one row is retained");
        let progress = match key.resume(matcher, 1) {
            Ok(progress) => progress,
            Err(failure) => match failure.rejection {
                // A resource or private value cannot equal an atom tuple.
                OwnedTermVisitCursorRejection::Resource
                | OwnedTermVisitCursorRejection::PrivateTerm => {
                    self.current = None;
                    return Ok(ResidentAcTabHostQueryStep::Pending);
                }
                OwnedTermVisitCursorRejection::Storage => {
                    return Err(ResidentAcTabHostQueryRejection::Allocation);
                }
                OwnedTermVisitCursorRejection::Visitor(never) => match never {},
                _ => return Err(ResidentAcTabHostQueryRejection::Projection),
            },
        };
        let complete = match progress {
            OwnedTermVisitCursorProgress::Pending { .. } => false,
            OwnedTermVisitCursorProgress::Ready { .. } => true,
            OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                key.reserve_work_capacity(required)
                    .map_err(|error| match error {
                        OwnedTermVisitCursorCapacityRejection::Storage => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?;
                false
            }
        };
        if !matcher.matched || complete {
            let (object, _, matcher) = self.current.take().expect("one row is retained");
            if !matcher.matched || matcher.position != matcher.len + 2 {
                return Ok(ResidentAcTabHostQueryStep::Pending);
            }
            self.terminal = true;
            let path = OwnedTermRolePath::root()
                .tuple_field(1)
                .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
            let value = match object.select_same_backing_roles(Box::new([path])) {
                Ok(selected) => selected.into_roles().pop(),
                Err(failure) => match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => None,
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        return Err(ResidentAcTabHostQueryRejection::Allocation);
                    }
                    _ => return Err(ResidentAcTabHostQueryRejection::Projection),
                },
            };
            return Ok(ResidentAcTabHostQueryStep::Found { value });
        }
        Ok(ResidentAcTabHostQueryStep::Pending)
    }
}

/// One immutable traversal of OTP application-master rows in `ac_tab`.
///
/// The key's application field is a wildcard. Neither the key nor an
/// unmatched row is copied into a process heap.
#[must_use = "an ac_tab master scan must advance or retire"]
pub struct ResidentAcTabApplicationMasters {
    rows: ResidentEtsBinaryInfoSource,
    current: Option<(OwnedTermVisitCursor, ResidentAcTabPidObserver)>,
    terminal: bool,
}

/// One bounded step in an application-master scan.
pub enum ResidentAcTabApplicationMastersStep {
    /// More immutable rows or value projection work remains.
    Pending,
    /// One row matched `{{application_master, _}, Pid}`.
    Master(Pid),
    /// Every row in the frozen table publication was examined.
    End,
}

#[derive(Default)]
struct ResidentAcTabPidObserver {
    observed: bool,
    pid: Option<Pid>,
}

impl OwnedTermBoundedVisitor for ResidentAcTabPidObserver {
    type Error = core::convert::Infallible;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        self.observed = true;
        if let OwnedTermBoundedVisitEvent::Pid(pid) = event {
            self.pid = Some(pid);
        }
        Ok(())
    }
}

impl ResidentAcTabApplicationMasters {
    /// Examine one row or one semantic value event from the frozen table.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` after the scan ends, `Allocation` if snapshot traversal
    /// or value-selection storage is refused, or `Projection` if the stored row
    /// or semantic cursor cannot satisfy the application-master projection.
    pub fn advance(
        &mut self,
    ) -> Result<ResidentAcTabApplicationMastersStep, ResidentAcTabHostQueryRejection> {
        if self.terminal {
            return Err(ResidentAcTabHostQueryRejection::Terminal);
        }
        if let Some((value, observer)) = self.current.as_mut() {
            let progress = match value.resume(observer, 1) {
                Ok(progress) => progress,
                Err(failure) => match failure.rejection {
                    OwnedTermVisitCursorRejection::Resource
                    | OwnedTermVisitCursorRejection::PrivateTerm => {
                        self.current = None;
                        return Ok(ResidentAcTabApplicationMastersStep::Pending);
                    }
                    OwnedTermVisitCursorRejection::Storage => {
                        return Err(ResidentAcTabHostQueryRejection::Allocation);
                    }
                    OwnedTermVisitCursorRejection::Visitor(never) => match never {},
                    _ => return Err(ResidentAcTabHostQueryRejection::Projection),
                },
            };
            if observer.observed {
                let pid = observer.pid.take();
                self.current = None;
                return Ok(match pid {
                    Some(pid) => ResidentAcTabApplicationMastersStep::Master(pid),
                    None => ResidentAcTabApplicationMastersStep::Pending,
                });
            }
            if let OwnedTermVisitCursorProgress::NeedCapacity { required, .. } = progress {
                value
                    .reserve_work_capacity(required)
                    .map_err(|error| match error {
                        OwnedTermVisitCursorCapacityRejection::Storage => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?;
            } else if matches!(progress, OwnedTermVisitCursorProgress::Ready { .. }) {
                return Err(ResidentAcTabHostQueryRejection::Projection);
            }
            return Ok(ResidentAcTabApplicationMastersStep::Pending);
        }

        let object = match &mut self.rows {
            ResidentEtsBinaryInfoSource::Hash(rows) => match rows.advance(1) {
                Ok(ResidentEtsHashSnapshotStep::Object { object, .. }) => Some(object),
                Ok(ResidentEtsHashSnapshotStep::End { .. }) => None,
                Ok(ResidentEtsHashSnapshotStep::Pending { .. }) => {
                    return Ok(ResidentAcTabApplicationMastersStep::Pending);
                }
                Err(failure)
                    if failure.rejection
                        == dreamvm_term::ResidentEtsSetStoreRejection::Allocation =>
                {
                    return Err(ResidentAcTabHostQueryRejection::Allocation);
                }
                Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
            },
            ResidentEtsBinaryInfoSource::Ordered(rows) => {
                rows.next().map_err(|error| match error {
                    crate::ResidentEtsOrderedRejection::Allocation => {
                        ResidentAcTabHostQueryRejection::Allocation
                    }
                    _ => ResidentAcTabHostQueryRejection::Projection,
                })?
            }
        };
        let Some(object) = object else {
            self.terminal = true;
            return Ok(ResidentAcTabApplicationMastersStep::End);
        };

        let root = OwnedTermRolePath::root();
        let third = root
            .tuple_field(2)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        match object.clone().select_same_backing_roles(Box::new([third])) {
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => {}
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
            Ok(_) => return Ok(ResidentAcTabApplicationMastersStep::Pending),
        }
        let key_path = root
            .tuple_field(0)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        let key = match object
            .clone()
            .select_same_backing_roles(Box::new([key_path]))
        {
            Ok(parts) => parts.into_roles().pop(),
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
            {
                return Ok(ResidentAcTabApplicationMastersStep::Pending);
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
        }
        .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
        let key_third = root
            .tuple_field(2)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        match key.clone().select_same_backing_roles(Box::new([key_third])) {
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => {}
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
            Ok(_) => return Ok(ResidentAcTabApplicationMastersStep::Pending),
        }
        let first = root
            .tuple_field(0)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        let second = root
            .tuple_field(1)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        // The application field is a wildcard. Projecting one tuple field
        // proves its presence without traversing its value.
        match key.clone().select_same_backing_roles(Box::new([second])) {
            Ok(_) => {}
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
            {
                return Ok(ResidentAcTabApplicationMastersStep::Pending);
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
        }
        let first = key
            .select_same_backing_roles(Box::new([first]))
            .map_err(|failure| match failure.rejection {
                dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                    ResidentAcTabHostQueryRejection::Allocation
                }
                _ => ResidentAcTabHostQueryRejection::Projection,
            })?
            .into_roles()
            .pop()
            .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
        if first.as_portable_atom() != Some(&Atom::known("application_master")) {
            return Ok(ResidentAcTabApplicationMastersStep::Pending);
        }
        let value_path = root
            .tuple_field(1)
            .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
        let value = match object.select_same_backing_roles(Box::new([value_path])) {
            Ok(parts) => parts.into_roles().pop(),
            Err(failure)
                if failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
            {
                return Ok(ResidentAcTabApplicationMastersStep::Pending);
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                return Err(ResidentAcTabHostQueryRejection::Allocation);
            }
            Err(_) => return Err(ResidentAcTabHostQueryRejection::Projection),
        }
        .ok_or(ResidentAcTabHostQueryRejection::Projection)?;
        self.current = Some((
            OwnedTermVisitCursor::new_for_diagnostic_observation(value),
            ResidentAcTabPidObserver::default(),
        ));
        Ok(ResidentAcTabApplicationMastersStep::Pending)
    }
}

/// One work-bounded, version-bound observation of table-owned binary leases.
#[must_use = "an ETS binary-info cursor must be advanced or retired"]
pub struct ResidentEtsBinaryInfoCursor {
    source: ResidentEtsBinaryInfoObjects,
    current: Option<OwnedTermVisitCursor>,
}

/// One bounded binary-info traversal outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsBinaryInfoProgress {
    /// The frozen table graph has more work.
    Pending {
        /// Exact semantic events consumed in this slice.
        work_charged: usize,
        /// Physical hash snapshot steps attempted in this slice.
        scan_work: usize,
    },
    /// One retained binary occurrence was observed.
    Descriptor {
        /// Opaque retained allocation data for this occurrence.
        info: BinaryRefcInfo,
        /// Exact semantic events consumed in this slice.
        work_charged: usize,
        /// Physical hash snapshot steps attempted in this slice.
        scan_work: usize,
    },
    /// The frozen table graph is complete.
    End {
        /// Physical hash snapshot steps attempted before exhaustion.
        scan_work: usize,
    },
}

/// Why a version-bound binary-info traversal could not continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsBinaryInfoRejection {
    /// Host-only traversal storage could not grow.
    Allocation,
    /// The immutable table or term graph failed its sealed contract.
    Projection,
}

/// Binary observation refusal and its attempted physical scan work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsBinaryInfoFailure {
    /// Original observation refusal.
    pub rejection: ResidentEtsBinaryInfoRejection,
    /// Physical hash snapshot steps attempted before refusal.
    pub scan_work: usize,
}

#[derive(Default)]
struct ResidentEtsBinaryInfoObserver {
    info: Option<BinaryRefcInfo>,
}

impl OwnedTermBoundedVisitor for ResidentEtsBinaryInfoObserver {
    type Error = core::convert::Infallible;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::BeginBinary {
                refc_info: Some(info),
                ..
            } => {
                debug_assert!(self.info.is_none(), "one work unit emits at most one event");
                self.info = Some(info);
            }
            // Resource custody is validated by the diagnostic cursor, but
            // native handles are not off-heap binary allocations.
            OwnedTermBoundedVisitEvent::Resource => {}
            _ => {}
        }
        Ok(())
    }
}

impl ResidentEtsBinaryInfoCursor {
    /// Observe only the exact hash key selected by the resident ETS route.
    pub fn from_hash_key(objects: ResidentEtsObjectCursor) -> Self {
        Self {
            source: ResidentEtsBinaryInfoObjects::HashKey(objects),
            current: None,
        }
    }

    /// Observe only the exact ordered key selected by the resident ETS route.
    pub fn from_ordered_key(objects: crate::ResidentEtsOrderedObjectCursor) -> Self {
        Self {
            source: ResidentEtsBinaryInfoObjects::OrderedKey(objects),
            current: None,
        }
    }

    /// An exact key absent from a live table has no binary references.
    pub fn empty_key() -> Self {
        Self {
            source: ResidentEtsBinaryInfoObjects::Empty,
            current: None,
        }
    }

    /// Advance at most one semantic graph event.
    ///
    /// Every object and all internal traversal owners remain held by the
    /// frozen source. MagicRef recovery hooks are not published because this
    /// diagnostic does not export any reference identity.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` when snapshot or semantic traversal storage is
    /// refused, or `Projection` when the frozen object cannot be observed by
    /// the binary-info cursor.
    ///
    /// # Panics
    ///
    /// Panics if the internal current-object state is absent after selection.
    pub fn advance(
        &mut self,
    ) -> Result<ResidentEtsBinaryInfoProgress, ResidentEtsBinaryInfoFailure> {
        if self.current.is_none() {
            let object = match &mut self.source {
                ResidentEtsBinaryInfoObjects::Table(ResidentEtsBinaryInfoSource::Hash(cursor)) => {
                    let step =
                        cursor
                            .advance(1)
                            .map_err(|failure| ResidentEtsBinaryInfoFailure {
                                rejection: if failure.rejection
                                    == dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                                {
                                    ResidentEtsBinaryInfoRejection::Allocation
                                } else {
                                    ResidentEtsBinaryInfoRejection::Projection
                                },
                                scan_work: failure.work,
                            })?;
                    return Ok(match step {
                        ResidentEtsHashSnapshotStep::Pending { work } => {
                            ResidentEtsBinaryInfoProgress::Pending {
                                work_charged: 0,
                                scan_work: work,
                            }
                        }
                        ResidentEtsHashSnapshotStep::End { work } => {
                            ResidentEtsBinaryInfoProgress::End { scan_work: work }
                        }
                        ResidentEtsHashSnapshotStep::Object { object, work } => {
                            self.current =
                                Some(OwnedTermVisitCursor::new_for_diagnostic_observation(object));
                            ResidentEtsBinaryInfoProgress::Pending {
                                work_charged: 0,
                                scan_work: work,
                            }
                        }
                    });
                }
                ResidentEtsBinaryInfoObjects::Table(ResidentEtsBinaryInfoSource::Ordered(
                    cursor,
                )) => match cursor.next() {
                    Ok(object) => object,
                    Err(crate::ResidentEtsOrderedRejection::Allocation) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Allocation,
                            scan_work: 0,
                        });
                    }
                    Err(_) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Projection,
                            scan_work: 0,
                        });
                    }
                },
                ResidentEtsBinaryInfoObjects::HashKey(cursor) => match cursor.next() {
                    Ok(object) => object,
                    Err(dreamvm_term::ResidentEtsSetStoreRejection::Allocation) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Allocation,
                            scan_work: 0,
                        });
                    }
                    Err(_) => {
                        return Err(ResidentEtsBinaryInfoFailure {
                            rejection: ResidentEtsBinaryInfoRejection::Projection,
                            scan_work: 0,
                        });
                    }
                },
                ResidentEtsBinaryInfoObjects::OrderedKey(cursor) => cursor.next(),
                ResidentEtsBinaryInfoObjects::Empty => None,
            };
            let Some(object) = object else {
                return Ok(ResidentEtsBinaryInfoProgress::End { scan_work: 0 });
            };
            self.current = Some(OwnedTermVisitCursor::new_for_diagnostic_observation(object));
        }

        self.advance_current()
            .map_err(|rejection| ResidentEtsBinaryInfoFailure {
                rejection,
                scan_work: 0,
            })
    }

    fn advance_current(
        &mut self,
    ) -> Result<ResidentEtsBinaryInfoProgress, ResidentEtsBinaryInfoRejection> {
        let cursor = self.current.as_mut().expect("a table object was selected");
        let mut observer = ResidentEtsBinaryInfoObserver::default();
        let progress =
            cursor
                .resume(&mut observer, 1)
                .map_err(|failure| match failure.rejection {
                    OwnedTermVisitCursorRejection::Storage => {
                        ResidentEtsBinaryInfoRejection::Allocation
                    }
                    OwnedTermVisitCursorRejection::Visitor(error) => match error {},
                    OwnedTermVisitCursorRejection::EmptyWorkBudget
                    | OwnedTermVisitCursorRejection::Projection
                    | OwnedTermVisitCursorRejection::Resource
                    | OwnedTermVisitCursorRejection::PrivateTerm
                    | OwnedTermVisitCursorRejection::MagicReferenceSave(_)
                    | OwnedTermVisitCursorRejection::Terminal => {
                        ResidentEtsBinaryInfoRejection::Projection
                    }
                })?;
        let (work_charged, ready) = match progress {
            OwnedTermVisitCursorProgress::Pending { work_charged } => (work_charged, false),
            OwnedTermVisitCursorProgress::Ready { work_charged } => (work_charged, true),
            OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged,
                required,
            } => {
                cursor
                    .reserve_work_capacity(required)
                    .map_err(|rejection| match rejection {
                        OwnedTermVisitCursorCapacityRejection::Storage => {
                            ResidentEtsBinaryInfoRejection::Allocation
                        }
                        OwnedTermVisitCursorCapacityRejection::CapacityShrink
                        | OwnedTermVisitCursorCapacityRejection::Terminal => {
                            ResidentEtsBinaryInfoRejection::Projection
                        }
                    })?;
                return Ok(ResidentEtsBinaryInfoProgress::Pending {
                    work_charged,
                    scan_work: 0,
                });
            }
        };
        if ready {
            drop(
                self.current
                    .take()
                    .expect("a ready cursor remains installed"),
            );
        }
        Ok(match observer.info {
            Some(info) => ResidentEtsBinaryInfoProgress::Descriptor {
                info,
                work_charged,
                scan_work: 0,
            },
            None => ResidentEtsBinaryInfoProgress::Pending {
                work_charged,
                scan_work: 0,
            },
        })
    }
}

/// Classification of a selected resident reference at the ETS boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsTidClass {
    /// The payload and identity name this live table.
    Live(TableId),
    /// The payload is an ETS tid, but the table no longer exists.
    Stale(TableId),
    /// The reference has no selected ETS marker payload.
    OrdinaryReference,
    /// The identity belongs to another VM.
    ForeignReference,
    /// The payload and reference directory disagree.
    Invariant,
}

/// Scalar and separately-owned options for selected table creation.
#[must_use = "selected ETS creation options may own heir data"]
pub struct ResidentEtsCreateOptions {
    /// Logical table kind.
    pub table_type: TableType,
    /// Read/write access policy.
    pub access: AccessMode,
    /// Whether the canonical name is a public table handle.
    pub named_table: bool,
    /// One-based tuple key field.
    pub keypos: usize,
    /// Parsed read-concurrency hint.
    pub read_concurrency: bool,
    /// Parsed write-concurrency hint.
    pub write_concurrency: WriteConcurrency,
    /// Parsed compressed-storage hint.
    pub compressed: bool,
    /// Parsed decentralized-counter hint.
    pub decentralized_counters: bool,
    /// Optional VM-local heir and independently owned transfer data.
    pub heir: Option<(Pid, Option<OwnedTerm>)>,
}

impl Default for ResidentEtsCreateOptions {
    fn default() -> Self {
        Self {
            table_type: TableType::Set,
            access: AccessMode::Protected,
            named_table: false,
            keypos: 1,
            read_concurrency: false,
            write_concurrency: WriteConcurrency::Off,
            compressed: false,
            decentralized_counters: false,
            heir: None,
        }
    }
}

/// Move-only input to one selected `ets:new/2` transaction.
#[must_use = "selected ETS creation input owns optional heir data"]
pub struct ResidentEtsCreateRequest {
    name: Atom,
    owner: Pid,
    options: ResidentEtsCreateOptions,
}

impl ResidentEtsCreateRequest {
    /// Retain the exact creation name, process owner, and parsed options.
    pub fn new(name: Atom, owner: Pid, options: ResidentEtsCreateOptions) -> Self {
        Self {
            name,
            owner,
            options,
        }
    }

    /// Recover every owned part after a prepublication refusal.
    pub fn into_parts(self) -> (Atom, Pid, ResidentEtsCreateOptions) {
        (self.name, self.owner, self.options)
    }
}

/// Why selected table creation failed before directory publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsCreateFailure {
    /// A retained host allocation failed.
    Allocation,
    /// The configured table or identity bound was reached.
    SystemLimit,
    /// A named table already owns the requested name.
    NameExists,
    /// Owner or heir belongs to another VM identity domain.
    ForeignVm,
    /// The parsed scalar option combination is invalid.
    InvalidOptions,
    /// A private directory invariant failed.
    Invariant,
}

impl From<VmIdentityError> for ResidentEtsCreateFailure {
    fn from(error: VmIdentityError) -> Self {
        match error {
            VmIdentityError::Terminal => Self::Invariant,
            _ => Self::SystemLimit,
        }
    }
}

/// A preparation refusal which returns the exact unconsumed creation input.
#[must_use = "the creation request must be restored or retired"]
pub struct ResidentEtsCreatePreparationFailure {
    request: ResidentEtsCreateRequest,
    reason: ResidentEtsCreateFailure,
}

impl ResidentEtsCreatePreparationFailure {
    /// Recover the request and typed refusal.
    pub fn into_parts(self) -> (ResidentEtsCreateRequest, ResidentEtsCreateFailure) {
        (self.request, self.reason)
    }
}

struct ResidentEtsTableOptions {
    table_type: TableType,
    named_table: bool,
    keypos: usize,
    read_concurrency: bool,
    write_concurrency: WriteConcurrency,
    compressed: bool,
    decentralized_counters: bool,
}

/// First-fixer clock values supplied by the scheduler's canonical clock.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsFixationTime {
    /// Native monotonic time exposed by `safe_fixed_monotonic_time`.
    pub monotonic: i64,
    /// Wall-clock timestamp captured at the same first-fix transition.
    pub timestamp: [u64; 3],
}

#[derive(Default)]
struct ResidentEtsFixation {
    revision: u64,
    processes: Vec<(Pid, u64)>,
    total: u64,
    time: Option<ResidentEtsFixationTime>,
}

/// A detached observation of the canonical table fixation metadata.
#[doc(hidden)]
pub struct ResidentEtsFixationSnapshot {
    /// Exact per-process nested fixation counts.
    pub processes: Vec<(Pid, u64)>,
    /// Total outstanding fixation count.
    pub total: u64,
    /// Clock values retained from the first outstanding fixation.
    pub time: Option<ResidentEtsFixationTime>,
}

/// Work-bounded detached observation under the table's sole fixation revision.
#[doc(hidden)]
#[must_use = "observation sources must retire after the resident lease"]
pub struct ResidentEtsFixationObservation {
    table: Arc<ResidentEtsTable>,
    revision: u64,
    length: usize,
    next: usize,
    snapshot: ResidentEtsFixationSnapshot,
}

impl ResidentEtsFixationObservation {
    /// Copy at most `budget` per-process entries from the qualified metadata.
    /// A stale observation retains its already copied sources for retirement.
    ///
    /// # Errors
    /// Returns `Stale` if fixation changed before copying completes, or
    /// `Invariant` if its admitted source length or capacity is inconsistent.
    pub fn advance(&mut self, budget: usize) -> Result<bool, ResidentEtsFixationRejection> {
        if self.next == self.length {
            return Ok(true);
        }
        let metadata = self
            .table
            .metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if metadata.fixation.revision != self.revision {
            return Err(ResidentEtsFixationRejection::Stale);
        }
        for _ in 0..budget {
            let Some(entry) = metadata.fixation.processes.get(self.next) else {
                return Err(ResidentEtsFixationRejection::Invariant);
            };
            if self.snapshot.processes.len() == self.snapshot.processes.capacity() {
                return Err(ResidentEtsFixationRejection::Invariant);
            }
            self.snapshot.processes.push(entry.clone());
            self.next += 1;
            if self.next == self.length {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Borrow immutable scalar and process roles only after bounded completion.
    #[must_use]
    pub fn snapshot(&self) -> Option<&ResidentEtsFixationSnapshot> {
        (self.next == self.length).then_some(&self.snapshot)
    }

    /// Prepare the same exact table after staleness without discarding this owner.
    ///
    /// # Errors
    /// Returns scratch refusal while this original observation remains owned.
    pub fn retry(&self) -> Result<Self, ResidentEtsFixationRejection> {
        self.table.prepare_fixation_observation()
    }

    /// Retire observation and table sources after the resident lease ends.
    ///
    /// # Errors
    /// Returns a contained final backing-owner panic.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

struct ResidentEtsTableMetadata {
    access: AccessMode,
    name: Atom,
    owner: Pid,
    heir: Option<(Pid, Option<OwnedTerm>)>,
    fixation: ResidentEtsFixation,
}

/// One selected table with typed metadata and table-owned Store state.
pub struct ResidentEtsTable {
    id: TableId,
    tid: ResidentEtsTid,
    options: ResidentEtsTableOptions,
    metadata: RwLock<ResidentEtsTableMetadata>,
    storage: ResidentEtsTableStorage,
}

enum ResidentEtsTableStorage {
    Hash(ResidentEtsHashTable),
    Ordered(ResidentEtsOrderedTable),
}

/// Exact table and original locator retained until a rename result is resident.
#[must_use = "a rename receipt must remain owned through commit or retirement"]
pub struct ResidentEtsPreparedRename {
    table: Arc<ResidentEtsTable>,
    locator: Option<Atom>,
    name: Atom,
    caller: Pid,
    super_user: bool,
}

/// Refusal of one qualified name publication; no name or index changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsRenameRejection {
    /// The exact table or original named locator is no longer live.
    Missing,
    /// The requested name is already indexed, including the current name.
    NameExists,
    /// The caller no longer has write access to the live table.
    Access,
    /// The names directory could not admit its new entry.
    Allocation,
    /// The directory generation cannot advance without wrapping.
    SystemLimit,
    /// An indexed identity differs from the retained exact table.
    Invariant,
}

impl ResidentEtsPreparedRename {
    /// Freeze the return shape without publishing the new name.
    pub fn result(&self) -> ResidentEtsInfoValue {
        if self.table.options.named_table {
            ResidentEtsInfoValue::Atom(self.name.clone())
        } else {
            ResidentEtsInfoValue::Tid(self.table.tid.clone())
        }
    }
}

/// Fully validated metadata changes, retained before their return is built.
#[doc(hidden)]
#[derive(Default)]
pub struct ResidentEtsSetOptions {
    /// `None` preserves the current protection.
    pub protection: Option<AccessMode>,
    /// `None` preserves the heir; `Some(None)` clears it. A PID without data
    /// retains OTP's shorthand that transfers ownership without a gift event.
    pub heir: Option<Option<(Pid, Option<OwnedTerm>)>>,
}

impl ResidentEtsSetOptions {
    /// Retire detached gift data outside all registry and resident guards.
    ///
    /// # Errors
    /// Returns a contained cleanup panic from its retained gift owner.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let gift = self.heir.take().flatten().and_then(|(_, data)| data);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(gift)))
    }
}

/// Exact fixation request retained until metadata and hash mode publish together.
#[doc(hidden)]
#[must_use = "a fixation receipt must publish or retire after the resident lease"]
pub struct ResidentEtsPreparedFixation {
    table: Arc<ResidentEtsTable>,
    caller: Pid,
    super_user: bool,
    fix: bool,
    release_all: bool,
    time: ResidentEtsFixationTime,
    prepared: Option<ResidentEtsFixationPreparation>,
    retired_processes: Vec<(Pid, u64)>,
}

/// Admitted current live identities for one process's preclose fixation release.
/// No object rows or table owners are frozen in this directory cohort.
#[doc(hidden)]
#[must_use = "exit fixation identities must be consumed or retired"]
pub struct ResidentEtsFixationExitScan {
    caller: Pid,
    snapshot: Box<[TableId]>,
    next: usize,
}

impl ResidentEtsFixationExitScan {
    /// Maximum table-release receipts in this admitted live identity cohort.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshot.len()
    }

    /// Whether the admitted live identity cohort contains no tables.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshot.is_empty()
    }

    /// Retire the admitted identity cohort after the resident lease ends.
    ///
    /// # Errors
    /// Returns a contained backing-owner cleanup incident.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// One bounded live-directory exit scan outcome.
#[doc(hidden)]
#[must_use = "a release request retains the exact table source"]
// Return the existing request without another allocation after directory scan.
// The terminal consumer retains it in its admitted cleanup cohort.
#[allow(clippy::large_enum_variant)]
pub enum ResidentEtsFixationExitStep {
    /// The supplied key budget was consumed without a live table request.
    Pending,
    /// Release this caller's entire nesting on the exact retained live table.
    Request(ResidentEtsPreparedFixation),
    /// Every originally live identity has been examined.
    Complete,
}

struct ResidentEtsFixationPreparation {
    revision: u64,
    length: usize,
    next: usize,
    processes: Vec<(Pid, u64)>,
    total: u64,
    caller_seen: bool,
    changed: bool,
    ready: bool,
    transition: Option<crate::selected_store::ResidentEtsHashVersionTransition>,
    #[cfg(feature = "fixation-exit-presence")]
    phase: ResidentEtsFixationPreparationPhase,
}

#[cfg(feature = "fixation-exit-presence")]
#[derive(Clone, Copy)]
enum ResidentEtsFixationPreparationPhase {
    Probe,
    AdmitCopy,
    Copy,
}

fn fixation_store_rejection(
    reason: dreamvm_term::ResidentEtsSetStoreRejection,
) -> ResidentEtsFixationRejection {
    match reason {
        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
            ResidentEtsFixationRejection::Allocation
        }
        dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
            ResidentEtsFixationRejection::SystemLimit
        }
        dreamvm_term::ResidentEtsSetStoreRejection::ForeignVm
        | dreamvm_term::ResidentEtsSetStoreRejection::Invariant => {
            ResidentEtsFixationRejection::Invariant
        }
    }
}

/// Refusal before canonical fixation metadata or storage publication changes.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsFixationRejection {
    /// Scratch storage was refused; the request remains retained.
    Allocation,
    /// Metadata or object publication changed; prepare a fresh receipt.
    Stale,
    /// The exact table is missing or read access has changed.
    Badarg,
    /// Checked nesting or revision bounds were exhausted.
    SystemLimit,
    /// Private table storage is inconsistent.
    Invariant,
}

impl ResidentEtsPreparedFixation {
    /// Exact table whose indexed identity must be revalidated at commit.
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
    /// Process whose nested fixation count changes.
    pub fn caller(&self) -> &Pid {
        &self.caller
    }
    /// Whether this request increments rather than releases a fixation.
    pub fn fixes(&self) -> bool {
        self.fix
    }
    /// Candidate first-fixer timestamp, unused for an already fixed table.
    pub fn time(&self) -> ResidentEtsFixationTime {
        self.time
    }
    /// Retain the same request for fresh preparation after a stale revision.
    /// The previous receipt still owns its prepared sources and must retire
    /// after the resident lease; this method never discards them.
    pub fn retry_request(&self) -> Self {
        Self {
            table: Arc::clone(&self.table),
            caller: self.caller.clone(),
            super_user: self.super_user,
            fix: self.fix,
            release_all: self.release_all,
            time: self.time,
            prepared: None,
            retired_processes: Vec::new(),
        }
    }

    /// Retire the exact table outside directory, metadata and resident guards.
    ///
    /// # Errors
    /// Returns a contained panic from final table retirement.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Exact source retained through one metadata update and postlease cleanup.
#[doc(hidden)]
#[must_use = "options and table owners must retire after the resident lease"]
pub struct ResidentEtsPreparedSetOptions {
    table: Arc<ResidentEtsTable>,
    locator: Option<Atom>,
    caller: Pid,
    options: ResidentEtsSetOptions,
    committed: bool,
}

impl ResidentEtsPreparedSetOptions {
    /// Borrow the requested heir for the scheduler's current liveness proof.
    #[must_use]
    pub fn heir(&self) -> Option<&Pid> {
        self.options
            .heir
            .as_ref()
            .and_then(Option::as_ref)
            .map(|(pid, _)| pid)
    }

    /// Retire unused gift and exact table owners separately after the lease.
    /// Both results return to the caller's existing first-incident cleanup
    /// carrier, which must contain retirement of any later panic payload.
    pub fn retire(self) -> [std::thread::Result<()>; 2] {
        let Self { table, options, .. } = self;
        [
            options.retire(),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table))),
        ]
    }
}

/// An options commit refuses before changing any field.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsSetOptionsRejection {
    /// The original table or named locator is no longer live.
    Missing,
    /// Only the current table owner may change these options.
    Access,
    /// The exact indexed identity or once-only commit law was violated.
    Invariant,
}

/// One exact table version prepared for atomic deletion of every object.
#[must_use = "a clear receipt must publish or retire outside the resident lease"]
pub struct ResidentEtsPreparedClear {
    table: Arc<ResidentEtsTable>,
    version: ResidentEtsClearVersion,
}

// The admitted clear receipt carries bounded preparation through retries.
// Boxing its transform would add a separate allocation and refusal boundary.
#[allow(clippy::large_enum_variant)]
enum ResidentEtsClearVersion {
    Hash {
        snapshot: crate::ResidentEtsHashTableSnapshot,
        replacement: Option<dreamvm_term::ResidentEtsHashStoreVersion>,
        transform: Option<dreamvm_term::ResidentEtsHashAnchorTransform>,
        source: Option<dreamvm_term::ResidentEtsHashStoreVersion>,
    },
    Ordered {
        snapshot: crate::ResidentEtsOrderedTableSnapshot,
        replacement: Option<crate::ResidentEtsOrderedStoreVersion>,
    },
}

/// Why an exact clear did not publish. The caller still owns its receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsClearRejection {
    /// The table is no longer indexed by this registry.
    Missing,
    /// Another object mutation changed the qualified version.
    StalePublication,
    /// The publication generation is exhausted.
    SystemLimit,
    /// The receipt names a different table owner or an impossible state.
    Invariant,
}

/// Displaced object storage, retained until after the resident lease ends.
#[must_use = "displaced table objects must retire outside the resident lease"]
pub enum ResidentEtsClearRetirement {
    /// Hash-backed persistent storage.
    Hash(dreamvm_term::ResidentEtsHashStoreVersion),
    /// Ordered persistent storage.
    Ordered(crate::ResidentEtsOrderedStoreVersion),
}

impl ResidentEtsPreparedClear {
    /// Whether bounded clear preparation already retains its replacement.
    #[doc(hidden)]
    #[must_use]
    pub fn is_prepared(&self) -> bool {
        match &self.version {
            ResidentEtsClearVersion::Hash { replacement, .. } => replacement.is_some(),
            ResidentEtsClearVersion::Ordered { replacement, .. } => replacement.is_some(),
        }
    }

    /// Number of objects in the exact version this receipt will replace.
    #[must_use]
    pub fn object_count(&self) -> usize {
        match &self.version {
            ResidentEtsClearVersion::Hash { snapshot, .. } => snapshot.object_count(),
            ResidentEtsClearVersion::Ordered { snapshot, .. } => snapshot.object_count(),
        }
    }
}

/// One unpublished table draft whose exact public handle can be built before
/// directory publication.
#[must_use = "an unpublished ETS table must be committed, restored, or retired"]
pub struct ResidentEtsPreparedCreate {
    table: Arc<ResidentEtsTable>,
}

impl ResidentEtsPreparedCreate {
    /// Clone the exact handle shell which will identify this draft after
    /// publication.
    #[must_use]
    pub fn public_handle(&self) -> ResidentEtsPublicHandle {
        self.table.public_handle()
    }

    /// Inspect the unpublished table for transaction-local result building.
    #[must_use]
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
}

/// A directory refusal which returns the exact unpublished draft.
#[must_use = "the unpublished ETS table must be restored or retired"]
pub struct ResidentEtsCreateCommitFailure {
    prepared: ResidentEtsPreparedCreate,
    reason: ResidentEtsCreateFailure,
}

impl ResidentEtsCreateCommitFailure {
    /// Recover the draft and typed refusal.
    pub fn into_parts(self) -> (ResidentEtsPreparedCreate, ResidentEtsCreateFailure) {
        (self.prepared, self.reason)
    }
}

/// Exact live-table receipt for allocation-free directory removal.
#[must_use = "a selected ETS deletion receipt must be committed or retired"]
pub struct ResidentEtsDeleteReceipt {
    table: Arc<ResidentEtsTable>,
}

impl ResidentEtsDeleteReceipt {
    /// Exact table retained by this receipt.
    #[must_use]
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
}

/// A deletion refusal which returns the exact live-table receipt.
#[must_use = "the selected ETS deletion receipt must be recovered or retired"]
pub struct ResidentEtsDeleteFailure {
    receipt: ResidentEtsDeleteReceipt,
    reason: ResidentEtsTableLookup,
}

impl ResidentEtsDeleteFailure {
    /// Recover the receipt and typed refusal.
    pub fn into_parts(self) -> (ResidentEtsDeleteReceipt, ResidentEtsTableLookup) {
        (self.receipt, self.reason)
    }
}

impl ResidentEtsTable {
    const INFO_BASE_WORDS: u64 = 300;
    const INFO_PER_OBJECT_WORDS: u64 = 6;

    /// Internal table identity.
    #[must_use]
    pub const fn id(&self) -> TableId {
        self.id
    }

    /// Admit a bounded fixation observation without copying the process list.
    /// Scalar roles are captured under one revision; scratch admission occurs
    /// outside the metadata guard and later copies revalidate that revision.
    ///
    /// # Errors
    /// Returns scratch refusal before copying any process identity.
    #[doc(hidden)]
    pub fn prepare_fixation_observation(
        self: &Arc<Self>,
    ) -> Result<ResidentEtsFixationObservation, ResidentEtsFixationRejection> {
        let (revision, length, total, time) = {
            let metadata = self
                .metadata
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                metadata.fixation.revision,
                metadata.fixation.processes.len(),
                metadata.fixation.total,
                metadata.fixation.time,
            )
        };
        let mut processes = Vec::new();
        processes
            .try_reserve_exact(length)
            .map_err(|_| ResidentEtsFixationRejection::Allocation)?;
        Ok(ResidentEtsFixationObservation {
            table: Arc::clone(self),
            revision,
            length,
            next: 0,
            snapshot: ResidentEtsFixationSnapshot {
                processes,
                total,
                time,
            },
        })
    }

    /// Clone the current canonical table name.
    #[must_use]
    pub fn name(&self) -> Atom {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .name
            .clone()
    }

    /// Logical table kind.
    #[must_use]
    pub const fn table_type(&self) -> TableType {
        self.options.table_type
    }

    /// One-based tuple key field.
    #[must_use]
    pub const fn keypos(&self) -> usize {
        self.options.keypos
    }

    /// Clone this table's stable anonymous identity for a continuation.
    /// The handle grants no lookup or access permission by itself.
    #[doc(hidden)]
    #[must_use]
    pub fn continuation_tid(&self) -> ResidentEtsTid {
        self.tid.clone()
    }

    /// Current public handle shape.
    #[must_use]
    pub fn public_handle(&self) -> ResidentEtsPublicHandle {
        if self.options.named_table {
            ResidentEtsPublicHandle::Named(self.name())
        } else {
            ResidentEtsPublicHandle::Anonymous(self.tid.clone())
        }
    }

    /// Clone the current owner identity.
    #[must_use]
    pub fn owner(&self) -> Pid {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner
            .clone()
    }

    fn owned_by(&self, owner: &Pid) -> bool {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner
            == *owner
    }

    /// Read the current access policy.
    #[must_use]
    pub fn access(&self) -> AccessMode {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .access
    }

    /// Parsed read-concurrency hint.
    #[must_use]
    pub const fn read_concurrency(&self) -> bool {
        self.options.read_concurrency
    }

    /// Parsed write-concurrency hint.
    #[must_use]
    pub const fn write_concurrency(&self) -> WriteConcurrency {
        self.options.write_concurrency
    }

    /// Parsed compressed-storage hint.
    #[must_use]
    pub const fn compressed(&self) -> bool {
        self.options.compressed
    }

    /// Parsed decentralized-counter hint.
    #[must_use]
    pub const fn decentralized_counters(&self) -> bool {
        self.options.decentralized_counters
    }

    /// Clone the current heir and independently owned transfer data.
    #[must_use]
    pub fn heir(&self) -> Option<(Pid, Option<OwnedTerm>)> {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .heir
            .clone()
    }

    /// Freeze the ordinary info fields in OTP's construction order.
    ///
    /// # Errors
    /// Returns a storage refusal before any metadata result is retained.
    ///
    /// # Panics
    /// Panics if an ordinary scalar metadata field has no scalar value.
    pub fn snapshot_info_all(
        &self,
    ) -> Result<ResidentEtsInfoValue, std::collections::TryReserveError> {
        use ResidentEtsInfoItem as Item;
        // erl_db.c::ets_info_1 prepends these fields to its result list.
        const ITEMS: [(&str, Item); 15] = [
            ("protection", Item::Protection),
            ("keypos", Item::Keypos),
            ("type", Item::Type),
            ("named_table", Item::NamedTable),
            ("node", Item::Node),
            ("size", Item::Size),
            ("name", Item::Name),
            ("heir", Item::Heir),
            ("owner", Item::Owner),
            ("memory", Item::Memory),
            ("compressed", Item::Compressed),
            ("write_concurrency", Item::WriteConcurrency),
            ("read_concurrency", Item::ReadConcurrency),
            ("decentralized_counters", Item::DecentralizedCounters),
            ("id", Item::Id),
        ];
        let mut fields = Vec::new();
        fields.try_reserve_exact(ITEMS.len())?;
        let metadata = self
            .metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = match &self.storage {
            ResidentEtsTableStorage::Hash(table) => table.object_count(),
            ResidentEtsTableStorage::Ordered(table) => table.object_count(),
        };
        for (name, item) in ITEMS {
            let value = match item {
                Item::Protection => {
                    ResidentEtsInfoValue::Atom(Atom::known(match metadata.access {
                        AccessMode::Public => "public",
                        AccessMode::Protected => "protected",
                        AccessMode::Private => "private",
                    }))
                }
                Item::WriteConcurrency => {
                    ResidentEtsInfoValue::WriteConcurrency(effective_write_concurrency(
                        self.options.table_type,
                        metadata.access,
                        self.options.write_concurrency,
                    ))
                }
                Item::Name => ResidentEtsInfoValue::Atom(metadata.name.clone()),
                Item::Owner => ResidentEtsInfoValue::Pid(metadata.owner.clone()),
                Item::Node => ResidentEtsInfoValue::Atom(metadata.owner.node_atom()),
                Item::Heir => match metadata.heir.as_ref() {
                    Some((heir, _)) => ResidentEtsInfoValue::Pid(heir.clone()),
                    None => ResidentEtsInfoValue::Atom(Atom::known("none")),
                },
                Item::Size => ResidentEtsInfoValue::Unsigned(count as u64),
                Item::Memory => ResidentEtsInfoValue::Unsigned(
                    Self::INFO_BASE_WORDS
                        .saturating_add((count as u64).saturating_mul(Self::INFO_PER_OBJECT_WORDS)),
                ),
                _ => self
                    .snapshot_info(item)
                    .value
                    .expect("ordinary info fields are scalar metadata"),
            };
            fields.push((Atom::known(name), value));
        }
        Ok(ResidentEtsInfoValue::Fields(fields))
    }

    /// Freeze one metadata or scalar `ets:info/2` result from this live table.
    ///
    /// `binary`, `stats`, `safe_fixed`, and `safe_fixed_monotonic_time`
    /// return no scalar value. Their bounded observations are driven separately
    /// so neither row nor fixer traversal monopolizes a scheduler slice.
    /// Use [`Self::prepare_fixation_observation`] for fixation fields.
    pub fn snapshot_info(&self, item: ResidentEtsInfoItem) -> ResidentEtsInfoSnapshot {
        let object_count = || match &self.storage {
            ResidentEtsTableStorage::Hash(table) => table.object_count(),
            ResidentEtsTableStorage::Ordered(table) => table.object_count(),
        };
        let value = match item {
            ResidentEtsInfoItem::Binary => None,
            ResidentEtsInfoItem::Compressed => {
                Some(ResidentEtsInfoValue::Boolean(self.options.compressed))
            }
            ResidentEtsInfoItem::DecentralizedCounters => Some(ResidentEtsInfoValue::Boolean(
                self.options.decentralized_counters,
            )),
            ResidentEtsInfoItem::Fixed => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(ResidentEtsInfoValue::Boolean(metadata.fixation.total != 0))
            }
            ResidentEtsInfoItem::SafeFixed | ResidentEtsInfoItem::SafeFixedMonotonicTime => None,
            ResidentEtsInfoItem::Heir => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(match metadata.heir.as_ref() {
                    Some((heir, _)) => ResidentEtsInfoValue::Pid(heir.clone()),
                    None => ResidentEtsInfoValue::Atom(Atom::known("none")),
                })
            }
            ResidentEtsInfoItem::Id => Some(ResidentEtsInfoValue::Tid(self.tid.clone())),
            ResidentEtsInfoItem::Keypos => {
                Some(ResidentEtsInfoValue::Unsigned(self.options.keypos as u64))
            }
            ResidentEtsInfoItem::Memory => {
                let words = Self::INFO_BASE_WORDS.saturating_add(
                    (object_count() as u64).saturating_mul(Self::INFO_PER_OBJECT_WORDS),
                );
                Some(ResidentEtsInfoValue::Unsigned(words))
            }
            ResidentEtsInfoItem::Name => Some(ResidentEtsInfoValue::Atom(self.name())),
            ResidentEtsInfoItem::NamedTable => {
                Some(ResidentEtsInfoValue::Boolean(self.options.named_table))
            }
            ResidentEtsInfoItem::Node => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(ResidentEtsInfoValue::Atom(metadata.owner.node_atom()))
            }
            ResidentEtsInfoItem::Owner => {
                let metadata = self
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some(ResidentEtsInfoValue::Pid(metadata.owner.clone()))
            }
            ResidentEtsInfoItem::Protection => Some(ResidentEtsInfoValue::Atom(Atom::known(
                match self.access() {
                    AccessMode::Public => "public",
                    AccessMode::Protected => "protected",
                    AccessMode::Private => "private",
                },
            ))),
            ResidentEtsInfoItem::ReadConcurrency => {
                Some(ResidentEtsInfoValue::Boolean(self.options.read_concurrency))
            }
            ResidentEtsInfoItem::Size => {
                Some(ResidentEtsInfoValue::Unsigned(object_count() as u64))
            }
            ResidentEtsInfoItem::Stats => Some(match &self.storage {
                ResidentEtsTableStorage::Ordered(_) => ResidentEtsInfoValue::Boolean(false),
                ResidentEtsTableStorage::Hash(table) => {
                    let statistics = table.snapshot().statistics();
                    ResidentEtsInfoValue::Statistics(ResidentEtsInfoStatistics {
                        active_slots: statistics.active_slots,
                        average: statistics.average,
                        real_deviation: statistics.real_deviation,
                        expected_deviation: statistics.expected_deviation,
                        minimum: statistics.minimum,
                        maximum: statistics.maximum,
                        kept_items: statistics.kept_items,
                        locks: 1,
                    })
                }
            }),
            ResidentEtsInfoItem::Type => Some(ResidentEtsInfoValue::Atom(Atom::known(match self
                .options
                .table_type
            {
                TableType::Set => "set",
                TableType::Bag => "bag",
                TableType::DuplicateBag => "duplicate_bag",
                TableType::OrderedSet => "ordered_set",
            }))),
            ResidentEtsInfoItem::WriteConcurrency => Some(ResidentEtsInfoValue::WriteConcurrency(
                effective_write_concurrency(
                    self.options.table_type,
                    self.access(),
                    self.options.write_concurrency,
                ),
            )),
        };
        ResidentEtsInfoSnapshot { item, value }
    }

    /// Freeze this exact storage publication for a bounded `info/2` binary
    /// lease walk.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the frozen backend cursor cannot reserve storage,
    /// or `Projection` if the immutable backend cannot supply its object cursor.
    pub fn begin_binary_info(
        &self,
    ) -> Result<ResidentEtsBinaryInfoCursor, ResidentEtsBinaryInfoRejection> {
        let source = match &self.storage {
            ResidentEtsTableStorage::Hash(table) => {
                ResidentEtsBinaryInfoSource::Hash(table.snapshot().begin_objects(false).map_err(
                    |rejection| match rejection {
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                            ResidentEtsBinaryInfoRejection::Allocation
                        }
                        _ => ResidentEtsBinaryInfoRejection::Projection,
                    },
                )?)
            }
            ResidentEtsTableStorage::Ordered(table) => ResidentEtsBinaryInfoSource::Ordered(
                table
                    .snapshot()
                    .begin_objects(false)
                    .map_err(|rejection| match rejection {
                        crate::ResidentEtsOrderedRejection::Allocation => {
                            ResidentEtsBinaryInfoRejection::Allocation
                        }
                        _ => ResidentEtsBinaryInfoRejection::Projection,
                    })?,
            ),
        };
        Ok(ResidentEtsBinaryInfoCursor {
            source: ResidentEtsBinaryInfoObjects::Table(source),
            current: None,
        })
    }

    /// Freeze one selected `slot/2` source after ordinary table access checks.
    /// Hash coordinates name physical head slots; ordered coordinates name
    /// zero-based node ranks. `None` is the exact terminal coordinate.
    ///
    /// # Errors
    /// `Projection` means an out-of-range coordinate or invalid source;
    /// `Allocation` leaves the original request available for retry.
    pub fn begin_slot(
        &self,
        slot: usize,
    ) -> Result<Option<ResidentEtsSlotCursor>, ResidentEtsRawKeyRejection> {
        match &self.storage {
            ResidentEtsTableStorage::Hash(table) => {
                let source = table.snapshot();
                if slot > 16 {
                    return Err(ResidentEtsRawKeyRejection::Projection);
                }
                if slot == 16 {
                    return Ok(None);
                }
                let cursor = source.begin_slots(slot).map_err(|reason| {
                    if reason == dreamvm_term::ResidentEtsSetStoreRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    }
                })?;
                Ok(Some(ResidentEtsSlotCursor::Hash(cursor)))
            }
            ResidentEtsTableStorage::Ordered(table) => {
                let source = table.snapshot();
                let count = source.object_count();
                if slot > count {
                    return Err(ResidentEtsRawKeyRejection::Projection);
                }
                if slot == count {
                    source.end_navigation();
                    return Ok(None);
                }
                #[cfg(feature = "ordered-slot-rank")]
                if source.object_count() == source.key_count() {
                    let cursor = source.begin_slot_rank(slot).map_err(|reason| {
                        if reason == crate::ResidentEtsOrderedRejection::Allocation {
                            ResidentEtsRawKeyRejection::Allocation
                        } else {
                            ResidentEtsRawKeyRejection::Projection
                        }
                    })?;
                    return Ok(Some(ResidentEtsSlotCursor::OrderedRank(cursor)));
                }
                let cursor = source.begin_navigation_objects(false).map_err(|reason| {
                    if reason == crate::ResidentEtsOrderedRejection::Allocation {
                        ResidentEtsRawKeyRejection::Allocation
                    } else {
                        ResidentEtsRawKeyRejection::Projection
                    }
                })?;
                Ok(Some(ResidentEtsSlotCursor::Ordered {
                    cursor,
                    skip: slot,
                    emitted: false,
                }))
            }
        }
    }

    /// Freeze one backend-order traversal for selected key navigation.
    /// Ordered tables traverse backward when `reverse` is true. Hash tables
    /// retain forward backend order, since their last/previous operations are
    /// synonymous with first/next. Access and live-table checks belong to the
    /// caller before this snapshot is taken.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the frozen backend cursor cannot reserve storage,
    /// or `Projection` if the immutable backend cannot supply its object cursor.
    pub fn begin_raw_keys(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection> {
        let source = match &self.storage {
            ResidentEtsTableStorage::Hash(table) => {
                ResidentEtsRawKeySource::Hash(table.snapshot().begin_keys().map_err(|reason| {
                    match reason {
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                            ResidentEtsRawKeyRejection::Allocation
                        }
                        _ => ResidentEtsRawKeyRejection::Projection,
                    }
                })?)
            }
            ResidentEtsTableStorage::Ordered(table) => ResidentEtsRawKeySource::Ordered(
                table
                    .snapshot()
                    .begin_navigation_objects(reverse)
                    .map_err(|reason| {
                        if reason == crate::ResidentEtsOrderedRejection::Allocation {
                            ResidentEtsRawKeyRejection::Allocation
                        } else {
                            ResidentEtsRawKeyRejection::Projection
                        }
                    })?,
            ),
        };
        Ok(ResidentEtsRawKeyCursor {
            source,
            keypos: self.options.keypos,
            pending: None,
        })
    }

    /// Freeze the exact ordered search topology for next or previous lookup.
    /// Hash tables retain their existing backend traversal.
    ///
    /// # Errors
    /// Returns the unchanged hash traversal admission refusal.
    pub fn begin_raw_neighbor(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection> {
        match &self.storage {
            ResidentEtsTableStorage::Ordered(table) => Ok(ResidentEtsRawKeyCursor {
                source: ResidentEtsRawKeySource::Neighbor(
                    table.snapshot().neighbor(reverse).map_err(|reason| {
                        if reason == crate::ResidentEtsOrderedRejection::Allocation {
                            ResidentEtsRawKeyRejection::Allocation
                        } else {
                            ResidentEtsRawKeyRejection::Projection
                        }
                    })?,
                ),
                keypos: self.options.keypos,
                pending: None,
            }),
            ResidentEtsTableStorage::Hash(_) => self.begin_raw_keys(reverse),
        }
    }

    /// Selected callback-free storage for a hash-backed table.
    #[must_use]
    pub fn hash(&self) -> Option<&ResidentEtsHashTable> {
        match &self.storage {
            ResidentEtsTableStorage::Hash(table) => Some(table),
            ResidentEtsTableStorage::Ordered(_) => None,
        }
    }

    /// Selected callback-free storage for an ordered table.
    #[must_use]
    pub fn ordered(&self) -> Option<&ResidentEtsOrderedTable> {
        match &self.storage {
            ResidentEtsTableStorage::Hash(_) => None,
            ResidentEtsTableStorage::Ordered(table) => Some(table),
        }
    }
}

/// Resolution of a selected table locator.
pub enum ResidentEtsTableLookup {
    /// The exact table remains live.
    Live(Arc<ResidentEtsTable>),
    /// A named table or valid ETS tid is stale.
    Missing,
    /// A reference was not an ETS tid.
    InvalidReference,
    /// The locator belongs to another VM.
    Foreign,
    /// A private identity invariant failed.
    Invariant,
}

impl fmt::Debug for ResidentEtsTableLookup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live(table) => formatter.debug_tuple("Live").field(&table.id()).finish(),
            Self::Missing => formatter.write_str("Missing"),
            Self::InvalidReference => formatter.write_str("InvalidReference"),
            Self::Foreign => formatter.write_str("Foreign"),
            Self::Invariant => formatter.write_str("Invariant"),
        }
    }
}

/// Selected ETS table directory for one exact VM identity domain.
pub struct ResidentEtsRegistry {
    vm: VmIdentityDomain,
    accounting: Option<AccountingContext>,
    tables: RwLock<HashMap<TableId, Arc<ResidentEtsTable>>>,
    names: RwLock<HashMap<Atom, TableId>>,
    references: RwLock<HashMap<Ref, TableId>>,
    compiled_specs: RwLock<HashMap<Ref, Weak<crate::SelectedEtsCompiledMatchSpec>>>,
    next_id: RwLock<u64>,
    max_tables: RwLock<u32>,
    directory_generation: RwLock<u64>,
}

impl ResidentEtsRegistry {
    /// Pinned OTP default `+e` table limit.
    pub const DEFAULT_MAX_TABLES: u32 = 8_192;

    /// Create an empty selected table directory for one VM.
    #[must_use]
    pub fn new(vm: VmIdentityDomain) -> Self {
        dreamvm_alloc::with_current_category(AllocationCategory::Ets, || Self {
            vm,
            accounting: dreamvm_alloc::capture_context(),
            tables: RwLock::new(HashMap::new()),
            names: RwLock::new(HashMap::new()),
            references: RwLock::new(HashMap::new()),
            compiled_specs: RwLock::new(HashMap::new()),
            next_id: RwLock::new(1),
            max_tables: RwLock::new(Self::DEFAULT_MAX_TABLES),
            directory_generation: RwLock::new(0),
        })
    }

    fn with_ets_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        match &self.accounting {
            Some(context) => context.with_scope(f),
            None => dreamvm_alloc::with_current_category(AllocationCategory::Ets, f),
        }
    }

    /// Bind this canonical directory as its VM's weak reference recovery service.
    /// Anonymous table handles recover only while the original table is indexed;
    /// compiled programs retain their independent weak payload lifetime.
    #[doc(hidden)]
    pub fn bind_reference_recovery(self: &Arc<Self>) {
        let recovery: Arc<dyn dreamvm_term::MagicReferenceRecovery> = self.clone();
        self.vm
            .bind_magic_reference_recovery(Arc::downgrade(&recovery));
    }

    pub(crate) fn publish_compiled_match_spec(
        self: &Arc<Self>,
        owner: &Arc<crate::SelectedEtsCompiledMatchSpec>,
    ) -> Result<(), std::collections::TryReserveError> {
        self.bind_reference_recovery();
        let mut entries = self
            .compiled_specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.try_reserve(1)?;
        assert!(
            !entries.contains_key(owner.identity()),
            "minted compiled identity is unique"
        );
        entries.insert(owner.identity().clone(), Arc::downgrade(owner));
        Ok(())
    }

    pub(crate) fn validate_compiled_match_spec(
        &self,
        owner: &Arc<crate::SelectedEtsCompiledMatchSpec>,
    ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
        let entries = self
            .compiled_specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries
            .get(owner.identity())
            .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), Arc::as_ptr(owner)))
        {
            Ok(())
        } else {
            Err(dreamvm_term::MagicReferenceSaveError::IdentityMismatch)
        }
    }

    pub(crate) fn remove_compiled_match_spec(&self, identity: &Ref) {
        self.compiled_specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(identity);
    }

    fn tables(&self) -> RwLockReadGuard<'_, HashMap<TableId, Arc<ResidentEtsTable>>> {
        self.tables
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn tables_mut(&self) -> RwLockWriteGuard<'_, HashMap<TableId, Arc<ResidentEtsTable>>> {
        self.tables
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Exact VM identity domain for decoding selected operands.
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.vm
    }

    /// Number of currently live selected tables.
    #[must_use]
    pub fn table_count(&self) -> usize {
        self.tables().len()
    }

    /// Freeze every currently live public handle under one directory version.
    ///
    /// OTP leaves `ets:all/0` order unspecified. The selected owner uses
    /// ascending internal table identity as a deterministic refinement, which
    /// is creation order among surviving tables.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if an exact-capacity directory snapshot cannot be
    /// reserved. No directory entry or generation changes.
    pub fn snapshot_all(
        &self,
    ) -> Result<ResidentEtsDirectorySnapshot, ResidentEtsDirectorySnapshotFailure> {
        let tables = self.tables();
        let generation = *self
            .directory_generation
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(tables.len())
            .map_err(|_| ResidentEtsDirectorySnapshotFailure::Allocation)?;
        if entries.capacity() != tables.len() {
            return Err(ResidentEtsDirectorySnapshotFailure::Allocation);
        }
        entries.extend(
            tables
                .iter()
                .map(|(id, table)| (*id, table.public_handle())),
        );
        entries.sort_unstable_by_key(|(id, _)| id.0);
        Ok(ResidentEtsDirectorySnapshot {
            generation,
            entries: entries.into_boxed_slice(),
        })
    }

    /// Copy plain metadata for ordinary break-handler observation.
    ///
    /// The directory read keeps table identities stable while each row is
    /// copied. The objects remain in their independent immutable versions;
    /// no process or table-owned term enters this host snapshot.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if table-order or output metadata storage cannot
    /// be reserved. The live directory remains unchanged.
    pub fn snapshot_host_table_infos(
        &self,
    ) -> Result<Vec<ResidentEtsHostTableInfo>, ResidentEtsDirectorySnapshotFailure> {
        let tables = self.tables();
        let mut ordered = Vec::new();
        ordered
            .try_reserve_exact(tables.len())
            .map_err(|_| ResidentEtsDirectorySnapshotFailure::Allocation)?;
        ordered.extend(tables.iter().map(|(id, table)| (*id, table)));
        ordered.sort_unstable_by_key(|(id, _)| id.0);
        let mut infos = Vec::new();
        infos
            .try_reserve_exact(ordered.len())
            .map_err(|_| ResidentEtsDirectorySnapshotFailure::Allocation)?;
        for (_, table) in ordered {
            infos.push(ResidentEtsHostTableInfo {
                owner: table.owner(),
                name: table.name(),
                table_type: table.table_type(),
                object_count: match &table.storage {
                    ResidentEtsTableStorage::Hash(store) => store.object_count(),
                    ResidentEtsTableStorage::Ordered(store) => store.object_count(),
                },
            });
        }
        Ok(infos)
    }

    /// Copy host table metadata without waiting for any ETS lock.
    ///
    /// The panic hook uses this separately from the ordinary blocking break
    /// observation. If any table is mutating, the entire ETS section is
    /// omitted rather than reporting a misleading partial table list.
    ///
    /// # Errors
    ///
    /// Returns `Deadline` if the supplied deadline expires, `Busy` if a
    /// directory, metadata, or store lock is unavailable or poisoned, or
    /// `Allocation` if snapshot storage cannot be reserved. No partial list
    /// is returned and the directory remains unchanged.
    pub fn try_snapshot_host_table_infos(
        &self,
        deadline: Option<Instant>,
    ) -> Result<Vec<ResidentEtsHostTableInfo>, ResidentEtsTryHostSnapshotFailure> {
        let expired = || deadline.is_some_and(|end| Instant::now() >= end);
        if expired() {
            return Err(ResidentEtsTryHostSnapshotFailure::Deadline);
        }
        let tables = self
            .tables
            .try_read()
            .map_err(|_| ResidentEtsTryHostSnapshotFailure::Busy)?;
        let mut ordered = Vec::new();
        ordered
            .try_reserve_exact(tables.len())
            .map_err(|_| ResidentEtsTryHostSnapshotFailure::Allocation)?;
        ordered.extend(tables.iter().map(|(id, table)| (*id, table)));
        ordered.sort_unstable_by_key(|(id, _)| id.0);
        if expired() {
            return Err(ResidentEtsTryHostSnapshotFailure::Deadline);
        }
        let mut infos = Vec::new();
        infos
            .try_reserve_exact(ordered.len())
            .map_err(|_| ResidentEtsTryHostSnapshotFailure::Allocation)?;
        for (_, table) in ordered {
            if expired() {
                return Err(ResidentEtsTryHostSnapshotFailure::Deadline);
            }
            let (owner, name) = {
                let metadata = table
                    .metadata
                    .try_read()
                    .map_err(|_| ResidentEtsTryHostSnapshotFailure::Busy)?;
                (metadata.owner.clone(), metadata.name.clone())
            };
            let object_count = match &table.storage {
                ResidentEtsTableStorage::Hash(store) => store
                    .try_object_count()
                    .ok_or(ResidentEtsTryHostSnapshotFailure::Busy)?,
                ResidentEtsTableStorage::Ordered(store) => store
                    .try_object_count()
                    .ok_or(ResidentEtsTryHostSnapshotFailure::Busy)?,
            };
            infos.push(ResidentEtsHostTableInfo {
                owner,
                name,
                table_type: table.table_type(),
                object_count,
            });
        }
        if expired() {
            return Err(ResidentEtsTryHostSnapshotFailure::Deadline);
        }
        Ok(infos)
    }

    /// Install the VM's configured `+e` limit.
    pub fn set_max_tables(&self, limit: u32) {
        *self
            .max_tables
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            limit.max(Self::DEFAULT_MAX_TABLES);
    }

    /// Effective VM table limit after OTP's default floor is applied.
    #[must_use]
    pub fn max_tables(&self) -> u32 {
        *self
            .max_tables
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Prepare one unpublished selected table and its exact public-handle
    /// shell.
    ///
    /// OTP constructs the table and anonymous tid before entering the global
    /// directory (`erl_db.c::ets_new_2`). The scheduler likewise builds the
    /// returned process term from this draft before calling
    /// [`commit_create`](Self::commit_create), so no heap allocation follows
    /// directory publication.
    ///
    /// # Errors
    ///
    /// Returns the exact request with `InvalidOptions`, `ForeignVm`, or
    /// `NameExists` when its options, identities, or name fail validation.
    /// `SystemLimit` reports exhausted table or reference identities, and
    /// `Invariant` reports a terminal VM identity domain. No table publishes.
    // Rejection retains the exact move-only request, including arbitrary heir
    // data. Boxing would add an allocation to this refusal path.
    #[allow(clippy::result_large_err)]
    pub fn prepare_create(
        &self,
        request: ResidentEtsCreateRequest,
    ) -> Result<ResidentEtsPreparedCreate, ResidentEtsCreatePreparationFailure> {
        self.with_ets_scope(|| self.prepare_create_in_ets_scope(request))
    }

    #[allow(
        clippy::result_large_err,
        reason = "creation refusal returns the original move-only request without another allocation"
    )]
    fn prepare_create_in_ets_scope(
        &self,
        request: ResidentEtsCreateRequest,
    ) -> Result<ResidentEtsPreparedCreate, ResidentEtsCreatePreparationFailure> {
        let reject = |request, reason| ResidentEtsCreatePreparationFailure { request, reason };
        if request.options.keypos == 0
            || (request.options.table_type == TableType::OrderedSet
                && matches!(
                    request.options.write_concurrency,
                    WriteConcurrency::ExplicitLocks(_)
                ))
        {
            return Err(reject(request, ResidentEtsCreateFailure::InvalidOptions));
        }
        if request.owner.local_parts(&self.vm).is_none()
            || request
                .options
                .heir
                .as_ref()
                .is_some_and(|(heir, _)| heir.local_parts(&self.vm).is_none())
        {
            return Err(reject(request, ResidentEtsCreateFailure::ForeignVm));
        }
        let max_tables = *self
            .max_tables
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.tables().len() >= max_tables as usize {
            return Err(reject(request, ResidentEtsCreateFailure::SystemLimit));
        }
        if request.options.named_table
            && self
                .names
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&request.name)
        {
            return Err(reject(request, ResidentEtsCreateFailure::NameExists));
        }

        let mut next_id = self
            .next_id
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sequence = *next_id;
        let Some(following) = sequence
            .checked_add(1)
            .filter(|_| sequence <= MAX_TID_SEQUENCE)
        else {
            return Err(reject(request, ResidentEtsCreateFailure::SystemLimit));
        };
        let id = TableId(sequence);
        let identity = match self.vm.mint_magic_ref([
            (sequence & TID_LOW_MASK) as u32,
            MAGIC_MARKER,
            (sequence >> 18) as u32,
        ]) {
            Ok(identity) => identity,
            Err(error) => return Err(reject(request, error.into())),
        };
        *next_id = following;
        drop(next_id);

        let payload = MagicPayload::new(Arc::new(ResidentEtsTidPayload { table: id }));
        let tid = ResidentEtsTid {
            table: id,
            identity,
            payload,
        };
        let ResidentEtsCreateRequest {
            name,
            owner,
            options:
                ResidentEtsCreateOptions {
                    table_type,
                    access,
                    named_table,
                    keypos,
                    read_concurrency,
                    write_concurrency,
                    compressed,
                    decentralized_counters,
                    heir,
                },
        } = request;
        let metadata = ResidentEtsTableMetadata {
            access,
            name,
            owner,
            heir,
            fixation: ResidentEtsFixation::default(),
        };
        let storage = if table_type.is_ordered() {
            ResidentEtsTableStorage::Ordered(ResidentEtsOrderedTable::new(id, self.vm.clone()))
        } else {
            ResidentEtsTableStorage::Hash(ResidentEtsHashTable::new(id, self.vm.clone()))
        };
        Ok(ResidentEtsPreparedCreate {
            table: Arc::new(ResidentEtsTable {
                id,
                tid,
                options: ResidentEtsTableOptions {
                    table_type,
                    named_table,
                    keypos,
                    read_concurrency,
                    write_concurrency,
                    compressed,
                    decentralized_counters,
                },
                metadata: RwLock::new(metadata),
                storage,
            }),
        })
    }

    /// Atomically publish one exact prepared table in every directory index.
    ///
    /// # Errors
    ///
    /// Returns the exact unpublished table with `SystemLimit` if the table or
    /// directory-generation bound is exhausted, `NameExists` if its name was
    /// taken, `Invariant` if an identity is already indexed, or `Allocation`
    /// if directory capacity cannot be reserved. Rejection publishes no index.
    pub fn commit_create(
        &self,
        prepared: ResidentEtsPreparedCreate,
    ) -> Result<Arc<ResidentEtsTable>, ResidentEtsCreateCommitFailure> {
        self.with_ets_scope(|| self.commit_create_in_ets_scope(prepared))
    }

    #[allow(
        clippy::result_large_err,
        reason = "publication refusal retains the unpublished table without a failure allocation"
    )]
    fn commit_create_in_ets_scope(
        &self,
        prepared: ResidentEtsPreparedCreate,
    ) -> Result<Arc<ResidentEtsTable>, ResidentEtsCreateCommitFailure> {
        let reject = |prepared, reason| ResidentEtsCreateCommitFailure { prepared, reason };
        let mut tables = self.tables_mut();
        let max_tables = *self
            .max_tables
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if tables.len() >= max_tables as usize {
            return Err(reject(prepared, ResidentEtsCreateFailure::SystemLimit));
        }
        let mut names = self
            .names
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if prepared.table.options.named_table && names.contains_key(&prepared.table.name()) {
            return Err(reject(prepared, ResidentEtsCreateFailure::NameExists));
        }
        let mut references = self
            .references
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut generation = self
            .directory_generation
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(next_generation) = generation.checked_add(1) else {
            return Err(reject(prepared, ResidentEtsCreateFailure::SystemLimit));
        };
        if tables.contains_key(&prepared.table.id())
            || references.contains_key(prepared.table.tid.identity())
        {
            return Err(reject(prepared, ResidentEtsCreateFailure::Invariant));
        }
        if tables.try_reserve(1).is_err()
            || references.try_reserve(1).is_err()
            || (prepared.table.options.named_table && names.try_reserve(1).is_err())
        {
            return Err(reject(prepared, ResidentEtsCreateFailure::Allocation));
        }

        let table = prepared.table;
        let id = table.id();
        references.insert(table.tid.identity().clone(), id);
        if table.options.named_table {
            names.insert(table.name(), id);
        }
        tables.insert(id, Arc::clone(&table));
        *generation = next_generation;
        Ok(table)
    }

    /// Publish the isolated-boot `ac_tab` only after both fixed environment
    /// rows have entered an unpublished selected table.
    ///
    /// Each `(key, row)` pair is already detached from a private term build.
    /// The scheduler constructs the exact `{env, kernel, Key}` keys and
    /// `{{env, kernel, Key}, true}` rows in this fixed argument order. The
    /// owner computes their routes with the same lexical hash as selected ETS
    /// lookups, and a failed preparation discards the entire unpublished
    /// draft. OTP's application controller remains the owner when it has
    /// already created `ac_tab`.
    ///
    /// # Errors
    ///
    /// Returns a typed creation, storage, or checked publication rejection
    /// before any incomplete table can become visible in the directory.
    #[doc(hidden)]
    pub fn publish_synthetic_ac_tab(
        &self,
        owner: Pid,
        connect_all: (OwnedTerm, OwnedTerm),
        prevent_overlapping_partitions: (OwnedTerm, OwnedTerm),
    ) -> Result<bool, ResidentEtsCreateFailure> {
        self.with_ets_scope(|| {
            self.publish_synthetic_ac_tab_in_ets_scope(
                owner,
                connect_all,
                prevent_overlapping_partitions,
            )
        })
    }

    fn publish_synthetic_ac_tab_in_ets_scope(
        &self,
        owner: Pid,
        connect_all: (OwnedTerm, OwnedTerm),
        prevent_overlapping_partitions: (OwnedTerm, OwnedTerm),
    ) -> Result<bool, ResidentEtsCreateFailure> {
        match self.resolve_name(&Atom::known("ac_tab")) {
            ResidentEtsTableLookup::Live(_) => return Ok(false),
            ResidentEtsTableLookup::Missing => {}
            _ => return Err(ResidentEtsCreateFailure::Invariant),
        }
        let options = ResidentEtsCreateOptions {
            table_type: TableType::Set,
            access: AccessMode::Public,
            named_table: true,
            read_concurrency: true,
            ..ResidentEtsCreateOptions::default()
        };
        let prepared = match self.prepare_create(ResidentEtsCreateRequest::new(
            Atom::known("ac_tab"),
            owner,
            options,
        )) {
            Ok(prepared) => prepared,
            Err(failure) => {
                return match failure.into_parts().1 {
                    ResidentEtsCreateFailure::NameExists => Ok(false),
                    reason => Err(reason),
                };
            }
        };
        let table = prepared
            .table()
            .hash()
            .ok_or(ResidentEtsCreateFailure::Invariant)?;
        for (name, (key, row)) in [
            (Atom::known("connect_all"), connect_all),
            (
                Atom::known("prevent_overlapping_partitions"),
                prevent_overlapping_partitions,
            ),
        ] {
            let hash = exact_hash_atom_tuple3([&Atom::known("env"), &Atom::known("kernel"), &name]);
            let route = table
                .snapshot()
                .query(hash)
                .map_err(|reason| match reason {
                    dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                        ResidentEtsCreateFailure::Allocation
                    }
                    dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
                        ResidentEtsCreateFailure::SystemLimit
                    }
                    _ => ResidentEtsCreateFailure::Invariant,
                })?;
            let collision_insertion = route.candidate_count();
            let mut objects = Vec::new();
            objects
                .try_reserve_exact(1)
                .map_err(|_| ResidentEtsCreateFailure::Allocation)?;
            objects.push(row);
            let mutation = route
                .prepare_missing_insert(key, objects, collision_insertion)
                .map_err(|failure| match failure.rejection() {
                    dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                        ResidentEtsCreateFailure::Allocation
                    }
                    dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
                        ResidentEtsCreateFailure::SystemLimit
                    }
                    _ => ResidentEtsCreateFailure::Invariant,
                })?;
            table.commit(mutation).map_err(|failure| {
                let (_, reason) = failure.into_parts();
                match reason {
                    crate::ResidentEtsSetCommitRejection::SystemLimit => {
                        ResidentEtsCreateFailure::SystemLimit
                    }
                    _ => ResidentEtsCreateFailure::Invariant,
                }
            })?;
        }
        match self.commit_create(prepared) {
            Ok(_) => Ok(true),
            Err(failure) => match failure.into_parts().1 {
                ResidentEtsCreateFailure::NameExists => Ok(false),
                reason => Err(reason),
            },
        }
    }

    /// Publish the isolated-boot `logger` table with its complete primary row.
    ///
    /// The scheduler builds the exact `{$primary_config$, Config}` row in a
    /// private term-owned plan and supplies the lexical hash of its key. The
    /// row enters an unpublished table before the directory exposes its name.
    /// A pre-existing OTP logger table always wins.
    #[doc(hidden)]
    pub fn publish_synthetic_logger(
        &self,
        owner: Pid,
        key: OwnedTerm,
        row: OwnedTerm,
        key_exact_hash: u64,
    ) -> Result<bool, ResidentEtsCreateFailure> {
        self.with_ets_scope(|| {
            self.publish_synthetic_logger_in_ets_scope(owner, key, row, key_exact_hash)
        })
    }

    fn publish_synthetic_logger_in_ets_scope(
        &self,
        owner: Pid,
        key: OwnedTerm,
        row: OwnedTerm,
        key_exact_hash: u64,
    ) -> Result<bool, ResidentEtsCreateFailure> {
        match self.resolve_name(&Atom::known("logger")) {
            ResidentEtsTableLookup::Live(_) => return Ok(false),
            ResidentEtsTableLookup::Missing => {}
            _ => return Err(ResidentEtsCreateFailure::Invariant),
        }
        let options = ResidentEtsCreateOptions {
            table_type: TableType::Set,
            named_table: true,
            read_concurrency: true,
            write_concurrency: WriteConcurrency::On,
            ..ResidentEtsCreateOptions::default()
        };
        let prepared = match self.prepare_create(ResidentEtsCreateRequest::new(
            Atom::known("logger"),
            owner,
            options,
        )) {
            Ok(prepared) => prepared,
            Err(failure) => {
                return match failure.into_parts().1 {
                    ResidentEtsCreateFailure::NameExists => Ok(false),
                    reason => Err(reason),
                };
            }
        };
        let table = prepared
            .table()
            .hash()
            .ok_or(ResidentEtsCreateFailure::Invariant)?;
        let route = table
            .snapshot()
            .query(key_exact_hash)
            .map_err(|reason| match reason {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsCreateFailure::Allocation
                }
                dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
                    ResidentEtsCreateFailure::SystemLimit
                }
                _ => ResidentEtsCreateFailure::Invariant,
            })?;
        let mut objects = Vec::new();
        objects
            .try_reserve_exact(1)
            .map_err(|_| ResidentEtsCreateFailure::Allocation)?;
        objects.push(row);
        let collision_insertion = route.candidate_count();
        let mutation = route
            .prepare_missing_insert(key, objects, collision_insertion)
            .map_err(|failure| match failure.rejection() {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsCreateFailure::Allocation
                }
                dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
                    ResidentEtsCreateFailure::SystemLimit
                }
                _ => ResidentEtsCreateFailure::Invariant,
            })?;
        table.commit(mutation).map_err(|failure| {
            let (_, reason) = failure.into_parts();
            match reason {
                crate::ResidentEtsSetCommitRejection::SystemLimit => {
                    ResidentEtsCreateFailure::SystemLimit
                }
                _ => ResidentEtsCreateFailure::Invariant,
            }
        })?;
        match self.commit_create(prepared) {
            Ok(_) => Ok(true),
            Err(failure) => match failure.into_parts().1 {
                ResidentEtsCreateFailure::NameExists => Ok(false),
                reason => Err(reason),
            },
        }
    }

    /// Remove only the taskless helper's synthetic logger table before OTP
    /// `logger_server` publishes its own named table.
    #[doc(hidden)]
    pub fn remove_synthetic_logger(&self, owner: &Pid) -> Result<bool, ResidentEtsCreateFailure> {
        let table = match self.resolve_name(&Atom::known("logger")) {
            ResidentEtsTableLookup::Missing => return Ok(false),
            ResidentEtsTableLookup::Live(table) => table,
            _ => return Err(ResidentEtsCreateFailure::Invariant),
        };
        if &table.owner() != owner {
            return Ok(false);
        }
        let receipt = self
            .prepare_delete(table)
            .map_err(|_| ResidentEtsCreateFailure::Invariant)?;
        self.commit_delete(receipt)
            .map_err(|_| ResidentEtsCreateFailure::Invariant)?;
        Ok(true)
    }

    /// Retain a validated fixation request without changing metadata or storage.
    /// The consumer must qualify read access and boolean syntax first.
    #[doc(hidden)]
    pub fn prepare_fixation(
        &self,
        table: Arc<ResidentEtsTable>,
        caller: Pid,
        super_user: bool,
        fix: bool,
        time: ResidentEtsFixationTime,
    ) -> ResidentEtsPreparedFixation {
        ResidentEtsPreparedFixation {
            table,
            caller,
            super_user,
            fix,
            release_all: false,
            time,
            prepared: None,
            retired_processes: Vec::new(),
        }
    }

    /// Admit current live table identities before any irreversible exit cleanup.
    /// This captures the current directory identity cohort; table rows remain live.
    ///
    /// # Errors
    /// Returns invalid caller or scratch refusal without changing metadata.
    pub fn begin_fixation_exit(
        &self,
        caller: Pid,
    ) -> Result<ResidentEtsFixationExitScan, ResidentEtsFixationRejection> {
        if caller.local_parts(&self.vm).is_none() {
            return Err(ResidentEtsFixationRejection::Badarg);
        }
        let tables = self.tables();
        let mut snapshot = Vec::new();
        snapshot
            .try_reserve_exact(tables.len())
            .map_err(|_| ResidentEtsFixationRejection::Allocation)?;
        if snapshot.capacity() != tables.len() {
            return Err(ResidentEtsFixationRejection::Allocation);
        }
        snapshot.extend(tables.keys().copied());
        snapshot.sort_unstable_by_key(|id| id.0);
        Ok(ResidentEtsFixationExitScan {
            caller,
            snapshot: snapshot.into_boxed_slice(),
            next: 0,
        })
    }

    /// Examine at most `budget` admitted live identities. A request remains
    /// owned by the terminal consumer until preparation, commit and source
    /// retirement settle, before this scan is advanced again.
    ///
    /// # Errors
    /// Returns a checked ordinal or private directory invariant rejection.
    pub fn advance_fixation_exit(
        &self,
        scan: &mut ResidentEtsFixationExitScan,
        budget: usize,
    ) -> Result<ResidentEtsFixationExitStep, ResidentEtsFixationRejection> {
        for _ in 0..budget {
            let Some(id) = scan.snapshot.get(scan.next).copied() else {
                return Ok(ResidentEtsFixationExitStep::Complete);
            };
            scan.next = scan
                .next
                .checked_add(1)
                .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
            let table = {
                let tables = self.tables();
                let Some(table) = tables.get(&id) else {
                    continue;
                };
                if table.id() != id {
                    return Err(ResidentEtsFixationRejection::Invariant);
                }
                let metadata = table
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if metadata.fixation.total == 0 {
                    continue;
                }
                Arc::clone(table)
            };
            let mut receipt = self.prepare_fixation(
                table,
                scan.caller.clone(),
                false,
                false,
                ResidentEtsFixationTime {
                    monotonic: 0,
                    timestamp: [0; 3],
                },
            );
            receipt.release_all = true;
            return Ok(ResidentEtsFixationExitStep::Request(receipt));
        }
        Ok(ResidentEtsFixationExitStep::Pending)
    }

    /// Prepare per-process nested counts and any final-purge version in bounded
    /// slices. The receipt retains all source versions on refusal.
    ///
    /// # Errors
    /// Returns scratch, stale, access or checked-bound refusal before effects.
    ///
    /// # Panics
    /// Panics if an admitted preparation disappears within the same call.
    pub fn advance_fixation(
        &self,
        receipt: &mut ResidentEtsPreparedFixation,
        budget: usize,
    ) -> Result<bool, ResidentEtsFixationRejection> {
        self.with_ets_scope(|| self.advance_fixation_in_ets_scope(receipt, budget))
    }

    fn advance_fixation_in_ets_scope(
        &self,
        receipt: &mut ResidentEtsPreparedFixation,
        budget: usize,
    ) -> Result<bool, ResidentEtsFixationRejection> {
        if budget == 0 {
            return Ok(false);
        }
        if receipt.prepared.is_none() {
            let (revision, length, total) = {
                let metadata = receipt
                    .table
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    metadata.fixation.revision,
                    metadata.fixation.processes.len(),
                    metadata.fixation.total,
                )
            };
            let capacity = length
                .checked_add(usize::from(receipt.fix))
                .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
            let mut processes = Vec::new();
            #[cfg(not(feature = "fixation-exit-presence"))]
            processes
                .try_reserve_exact(capacity)
                .map_err(|_| ResidentEtsFixationRejection::Allocation)?;
            #[cfg(feature = "fixation-exit-presence")]
            if !receipt.release_all {
                processes
                    .try_reserve_exact(capacity)
                    .map_err(|_| ResidentEtsFixationRejection::Allocation)?;
            }
            receipt.prepared = Some(ResidentEtsFixationPreparation {
                revision,
                length,
                next: 0,
                processes,
                total,
                caller_seen: false,
                changed: false,
                ready: false,
                transition: None,
                #[cfg(feature = "fixation-exit-presence")]
                phase: if receipt.release_all {
                    ResidentEtsFixationPreparationPhase::Probe
                } else {
                    ResidentEtsFixationPreparationPhase::Copy
                },
            });
            return Ok(false);
        }
        let prepared = receipt
            .prepared
            .as_mut()
            .expect("fixation preparation was admitted");
        if prepared.ready {
            return Ok(true);
        }
        #[cfg(feature = "fixation-exit-presence")]
        match prepared.phase {
            ResidentEtsFixationPreparationPhase::Probe => {
                let metadata = receipt
                    .table
                    .metadata
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if metadata.fixation.revision != prepared.revision {
                    return Err(ResidentEtsFixationRejection::Stale);
                }
                for _ in 0..budget {
                    if prepared.next == prepared.length {
                        break;
                    }
                    let (pid, _) = metadata
                        .fixation
                        .processes
                        .get(prepared.next)
                        .ok_or(ResidentEtsFixationRejection::Invariant)?;
                    prepared.next += 1;
                    if pid == &receipt.caller {
                        // A member still uses the complete original copy and
                        // release protocol; the probe grants no commit authority.
                        prepared.phase = ResidentEtsFixationPreparationPhase::AdmitCopy;
                        prepared.next = 0;
                        return Ok(false);
                    }
                }
                if prepared.next == prepared.length {
                    // No PID owner or replacement buffer is needed. Commit
                    // still revalidates the exact table/caller and revision.
                    prepared.ready = true;
                    return Ok(true);
                }
                return Ok(false);
            }
            ResidentEtsFixationPreparationPhase::AdmitCopy => {
                let capacity = prepared
                    .length
                    .checked_add(usize::from(receipt.fix))
                    .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
                // Preserve original capacity-before-copy-revision ordering.
                // No directory/metadata/publication guard spans this reserve.
                if prepared.processes.try_reserve_exact(capacity).is_err() {
                    // The unpublished probe contains only scalars and an empty
                    // Vec. Original allocation refusal leaves fresh capture for
                    // retry rather than retaining a stale admitted copy seat.
                    receipt.prepared = None;
                    return Err(ResidentEtsFixationRejection::Allocation);
                }
                prepared.phase = ResidentEtsFixationPreparationPhase::Copy;
                return Ok(false);
            }
            ResidentEtsFixationPreparationPhase::Copy => {}
        }
        if prepared.next < prepared.length {
            let metadata = receipt
                .table
                .metadata
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if metadata.fixation.revision != prepared.revision {
                return Err(ResidentEtsFixationRejection::Stale);
            }
            for _ in 0..budget {
                let Some((pid, count)) = metadata.fixation.processes.get(prepared.next) else {
                    break;
                };
                let mut count = *count;
                if pid == &receipt.caller {
                    prepared.caller_seen = true;
                    prepared.changed = true;
                    if receipt.fix {
                        count = count
                            .checked_add(1)
                            .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
                        prepared.total = prepared
                            .total
                            .checked_add(1)
                            .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
                    } else {
                        let released = if receipt.release_all { count } else { 1 };
                        count = count
                            .checked_sub(released)
                            .ok_or(ResidentEtsFixationRejection::Invariant)?;
                        prepared.total = prepared
                            .total
                            .checked_sub(released)
                            .ok_or(ResidentEtsFixationRejection::Invariant)?;
                    }
                }
                if count != 0 {
                    prepared.processes.push((pid.clone(), count));
                }
                prepared.next += 1;
                if prepared.next == prepared.length {
                    break;
                }
            }
            return Ok(false);
        }
        if receipt.fix && !prepared.caller_seen {
            prepared.total = prepared
                .total
                .checked_add(1)
                .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
            prepared.processes.push((receipt.caller.clone(), 1));
            prepared.caller_seen = true;
            prepared.changed = true;
        }
        if prepared.transition.is_none() && prepared.changed {
            let metadata = receipt
                .table
                .metadata
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if metadata.fixation.revision != prepared.revision {
                return Err(ResidentEtsFixationRejection::Stale);
            }
            let changes_mode = (metadata.fixation.total == 0) != (prepared.total == 0);
            if changes_mode && let ResidentEtsTableStorage::Hash(storage) = &receipt.table.storage {
                prepared.transition = Some(
                    storage
                        .snapshot()
                        .fixation_replacement(prepared.total != 0)
                        .map_err(fixation_store_rejection)?,
                );
                return Ok(false);
            }
        }
        if let Some(transition) = prepared.transition.as_mut()
            && !transition
                .advance(budget)
                .map_err(fixation_store_rejection)?
        {
            return Ok(false);
        }
        prepared.ready = true;
        Ok(true)
    }

    /// Atomically publish prepared counts and a first/final hash mode transition.
    /// `time` is sampled by the caller at this actual commit attempt; nested
    /// fixers retain the existing first-fix clock. Displaced storage is returned
    /// for postlease retirement, while the receipt retains preparation sources.
    ///
    /// # Errors
    /// Returns access, stale, exhausted or structural refusal without effects.
    pub fn commit_fixation(
        &self,
        receipt: &mut ResidentEtsPreparedFixation,
        time: ResidentEtsFixationTime,
    ) -> Result<Option<ResidentEtsClearRetirement>, ResidentEtsFixationRejection> {
        if receipt.caller.local_parts(&self.vm).is_none() {
            return Err(ResidentEtsFixationRejection::Badarg);
        }
        let tables = self.tables();
        if !tables
            .get(&receipt.table.id())
            .is_some_and(|current| Arc::ptr_eq(current, &receipt.table))
        {
            return Err(ResidentEtsFixationRejection::Badarg);
        }
        let mut metadata = receipt
            .table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !receipt.release_all
            && !receipt.super_user
            && metadata.access == AccessMode::Private
            && metadata.owner != receipt.caller
        {
            return Err(ResidentEtsFixationRejection::Badarg);
        }
        let prepared = receipt
            .prepared
            .as_mut()
            .ok_or(ResidentEtsFixationRejection::Invariant)?;
        if !prepared.ready || !receipt.retired_processes.is_empty() {
            return Err(ResidentEtsFixationRejection::Invariant);
        }
        if metadata.fixation.revision != prepared.revision {
            return Err(ResidentEtsFixationRejection::Stale);
        }
        if !prepared.changed {
            return Ok(None);
        }
        let revision = metadata
            .fixation
            .revision
            .checked_add(1)
            .ok_or(ResidentEtsFixationRejection::SystemLimit)?;
        let displaced = if let Some(transition) = prepared.transition.as_mut() {
            let ResidentEtsTableStorage::Hash(storage) = &receipt.table.storage else {
                return Err(ResidentEtsFixationRejection::Invariant);
            };
            Some(ResidentEtsClearRetirement::Hash(
                storage
                    .commit_fixation_version(transition)
                    .map_err(|reason| match reason {
                        crate::ResidentEtsSetCommitRejection::StalePublication => {
                            ResidentEtsFixationRejection::Stale
                        }
                        crate::ResidentEtsSetCommitRejection::SystemLimit => {
                            ResidentEtsFixationRejection::SystemLimit
                        }
                        crate::ResidentEtsSetCommitRejection::Invariant => {
                            ResidentEtsFixationRejection::Invariant
                        }
                    })?,
            ))
        } else {
            None
        };
        let was_unfixed = metadata.fixation.total == 0;
        receipt.retired_processes = core::mem::replace(
            &mut metadata.fixation.processes,
            core::mem::take(&mut prepared.processes),
        );
        metadata.fixation.total = prepared.total;
        metadata.fixation.revision = revision;
        if prepared.total == 0 {
            metadata.fixation.time = None;
        } else if was_unfixed {
            metadata.fixation.time = Some(time);
        }
        Ok(displaced)
    }

    /// Retain a decoded rename request without changing the directory.
    /// The interpreter has already validated write access and the atom name.
    pub fn prepare_rename(
        &self,
        table: Arc<ResidentEtsTable>,
        locator: Option<Atom>,
        name: Atom,
        caller: Pid,
        super_user: bool,
    ) -> ResidentEtsPreparedRename {
        ResidentEtsPreparedRename {
            table,
            locator,
            name,
            caller,
            super_user,
        }
    }

    /// Publish a rename only after its return value is resident.
    ///
    /// The caller retains the receipt through every outcome and retires it
    /// after its resident lease ends. Named indexes and current metadata change
    /// under the same directory locks; anonymous identities remain unchanged.
    ///
    /// # Errors
    /// Returns missing or changed locator, a named collision, allocation refusal,
    /// generation exhaustion, or an exact-directory invariant rejection before
    /// changing any metadata or index.
    pub fn commit_rename(
        &self,
        receipt: &ResidentEtsPreparedRename,
    ) -> Result<(), ResidentEtsRenameRejection> {
        self.with_ets_scope(|| self.commit_rename_in_ets_scope(receipt))
    }

    fn commit_rename_in_ets_scope(
        &self,
        receipt: &ResidentEtsPreparedRename,
    ) -> Result<(), ResidentEtsRenameRejection> {
        let tables = self.tables_mut();
        let Some(current) = tables.get(&receipt.table.id()) else {
            return Err(ResidentEtsRenameRejection::Missing);
        };
        if !Arc::ptr_eq(current, &receipt.table) {
            return Err(ResidentEtsRenameRejection::Invariant);
        }
        let mut names = self
            .names
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let references = self
            .references
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut generation = self
            .directory_generation
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut metadata = receipt
            .table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if references.get(receipt.table.tid.identity()) != Some(&receipt.table.id()) {
            return Err(ResidentEtsRenameRejection::Invariant);
        }
        if !receipt.super_user
            && metadata.access != AccessMode::Public
            && metadata.owner != receipt.caller
        {
            return Err(ResidentEtsRenameRejection::Access);
        }
        if receipt
            .locator
            .as_ref()
            .is_some_and(|name| *name != metadata.name)
        {
            return Err(ResidentEtsRenameRejection::Missing);
        }
        let next_generation = generation
            .checked_add(1)
            .ok_or(ResidentEtsRenameRejection::SystemLimit)?;
        if receipt.table.options.named_table {
            if names.get(&metadata.name) != Some(&receipt.table.id()) {
                return Err(ResidentEtsRenameRejection::Invariant);
            }
            // OTP insert_named_tab also rejects renaming to the current name.
            if names.contains_key(&receipt.name) {
                return Err(ResidentEtsRenameRejection::NameExists);
            }
            names
                .try_reserve(1)
                .map_err(|_| ResidentEtsRenameRejection::Allocation)?;
            names.insert(receipt.name.clone(), receipt.table.id());
            names.remove(&metadata.name);
        }
        metadata.name = receipt.name.clone();
        *generation = next_generation;
        Ok(())
    }

    /// Retain one exact owner-transfer request before gift detachment.
    #[doc(hidden)]
    pub fn prepare_give_away(
        &self,
        table: Arc<ResidentEtsTable>,
        locator: Option<Atom>,
        caller: Pid,
        recipient: Pid,
    ) -> ResidentEtsPreparedGiveAway {
        let handle = table.public_handle();
        ResidentEtsPreparedGiveAway {
            table,
            locator,
            caller,
            recipient,
            handle,
            gift: None,
            committed: false,
        }
    }

    /// Move ownership and the original gift source through one directory claim.
    /// The recipient liveness observation occurs under that same claim, so a
    /// concurrent recipient exit subsequently settles the transferred table.
    ///
    /// # Errors
    /// Returns missing-table, ownership or recipient refusal before mutation;
    /// the original receipt retains its graph and identity on every refusal.
    #[doc(hidden)]
    pub fn commit_give_away(
        &self,
        receipt: &mut ResidentEtsPreparedGiveAway,
        mut recipient_is_live: impl FnMut(&Pid) -> bool,
    ) -> Result<ResidentEtsOwnerTransfer, ResidentEtsSetOptionsRejection> {
        if receipt.committed || receipt.gift.is_none() {
            return Err(ResidentEtsSetOptionsRejection::Invariant);
        }
        let tables = self.tables_mut();
        let Some(table) = tables.get(&receipt.table.id()) else {
            return Err(ResidentEtsSetOptionsRejection::Missing);
        };
        if !Arc::ptr_eq(table, &receipt.table) {
            return Err(ResidentEtsSetOptionsRejection::Invariant);
        }
        let names = self
            .names
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let references = self
            .references
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut metadata = table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if references.get(table.tid.identity()) != Some(&table.id())
            || (table.options.named_table && names.get(&metadata.name) != Some(&table.id()))
        {
            return Err(ResidentEtsSetOptionsRejection::Invariant);
        }
        if receipt
            .locator
            .as_ref()
            .is_some_and(|name| *name != metadata.name)
        {
            return Err(ResidentEtsSetOptionsRejection::Missing);
        }
        if metadata.owner != receipt.caller
            || receipt.recipient == receipt.caller
            || receipt.recipient.local_parts(&self.vm).is_none()
            || !recipient_is_live(&receipt.recipient)
        {
            return Err(ResidentEtsSetOptionsRejection::Access);
        }
        // Every field is admitted before the scalar ownership publication.
        let transfer = ResidentEtsOwnerTransfer {
            recipient: receipt.recipient.clone(),
            handle: receipt.handle.clone(),
            previous_owner: receipt.caller.clone(),
            data: receipt.gift.take().expect("qualified gift"),
        };
        metadata.owner = receipt.recipient.clone();
        receipt.committed = true;
        Ok(transfer)
    }

    /// Retain validated options until the scheduler installs their `true` result.
    #[doc(hidden)]
    pub fn prepare_setopts(
        &self,
        table: Arc<ResidentEtsTable>,
        locator: Option<Atom>,
        caller: Pid,
        options: ResidentEtsSetOptions,
    ) -> ResidentEtsPreparedSetOptions {
        ResidentEtsPreparedSetOptions {
            table,
            locator,
            caller,
            options,
            committed: false,
        }
    }

    /// Publish a fully admitted owner-only options change without allocation.
    /// The old gift returns to the caller for postlease retirement. If the
    /// requested heir is dead, its unused gift remains in the receipt.
    ///
    /// # Errors
    /// Returns exact-identity, original-locator, owner, or replay refusal before
    /// mutation. The receipt retains all original source owners on refusal.
    pub fn commit_setopts(
        &self,
        receipt: &mut ResidentEtsPreparedSetOptions,
        heir_alive: bool,
    ) -> Result<Option<OwnedTerm>, ResidentEtsSetOptionsRejection> {
        if receipt.committed {
            return Err(ResidentEtsSetOptionsRejection::Invariant);
        }
        let tables = self.tables();
        let Some(table) = tables.get(&receipt.table.id()) else {
            return Err(ResidentEtsSetOptionsRejection::Missing);
        };
        if !Arc::ptr_eq(table, &receipt.table) {
            return Err(ResidentEtsSetOptionsRejection::Invariant);
        }
        let names = self
            .names
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let references = self
            .references
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut metadata = table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if references.get(table.tid.identity()) != Some(&table.id())
            || (table.options.named_table && names.get(&metadata.name) != Some(&table.id()))
        {
            return Err(ResidentEtsSetOptionsRejection::Invariant);
        }
        if receipt
            .locator
            .as_ref()
            .is_some_and(|name| *name != metadata.name)
        {
            return Err(ResidentEtsSetOptionsRejection::Missing);
        }
        if metadata.owner != receipt.caller {
            return Err(ResidentEtsSetOptionsRejection::Access);
        }
        let displaced = if receipt.options.heir.is_some() {
            let new = if heir_alive {
                receipt.options.heir.take().flatten()
            } else {
                None
            };
            let old = core::mem::replace(&mut metadata.heir, new);
            old.and_then(|(_, gift)| gift)
        } else {
            None
        };
        if let Some(access) = receipt.options.protection {
            metadata.access = access;
        }
        receipt.committed = true;
        Ok(displaced)
    }

    /// Resolve one canonical named-table atom.
    #[must_use]
    pub fn resolve_name(&self, name: &Atom) -> ResidentEtsTableLookup {
        // Directory writers take tables before names. Retain both observations
        // so a rename cannot separate a name lookup from its table identity.
        let tables = self.tables();
        let Some(id) = self
            .names
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .copied()
        else {
            return ResidentEtsTableLookup::Missing;
        };
        match tables.get(&id).cloned() {
            Some(table) => ResidentEtsTableLookup::Live(table),
            None => ResidentEtsTableLookup::Invariant,
        }
    }

    /// Begin a bounded host observation of OTP's named `ac_tab`.
    ///
    /// The caller supplies detached canonical atom names and the same reader
    /// identity used by ordinary ETS reads. The immutable table snapshot
    /// remains valid after directory publication changes. A missing table is
    /// reported separately from an absent key.
    ///
    /// # Errors
    ///
    /// Returns `AccessDenied` for a private table owned by another process,
    /// `Allocation` if its immutable row cursor cannot reserve storage, or
    /// `Projection` if directory resolution or backend cursor creation fails
    /// its invariant. An absent `ac_tab` returns `None`.
    pub fn begin_ac_tab_host_query(
        &self,
        reader: &Pid,
        key: ResidentAcTabHostKey,
    ) -> Result<Option<ResidentAcTabHostQuery>, ResidentAcTabHostQueryRejection> {
        let table = match self.resolve_name(&Atom::known("ac_tab")) {
            ResidentEtsTableLookup::Live(table) => table,
            ResidentEtsTableLookup::Missing => return Ok(None),
            _ => return Err(ResidentAcTabHostQueryRejection::Projection),
        };
        if table.access() == AccessMode::Private && table.owner() != *reader {
            return Err(ResidentAcTabHostQueryRejection::AccessDenied);
        }
        let (atoms, atom_count) = match key {
            ResidentAcTabHostKey::ApplicationMaster(application) => (
                [
                    Some(Atom::known("application_master")),
                    Some(application),
                    None,
                ],
                2,
            ),
            ResidentAcTabHostKey::Environment { application, key } => {
                ([Some(Atom::known("env")), Some(application), Some(key)], 3)
            }
        };
        let rows = match &table.storage {
            ResidentEtsTableStorage::Hash(store) => {
                ResidentEtsBinaryInfoSource::Hash(store.snapshot().begin_objects(false).map_err(
                    |error| match error {
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    },
                )?)
            }
            ResidentEtsTableStorage::Ordered(store) => ResidentEtsBinaryInfoSource::Ordered(
                store
                    .snapshot()
                    .begin_objects(false)
                    .map_err(|error| match error {
                        crate::ResidentEtsOrderedRejection::Allocation => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?,
            ),
        };
        Ok(Some(ResidentAcTabHostQuery {
            rows,
            atoms,
            atom_count,
            keypos: table.keypos(),
            current: None,
            terminal: false,
        }))
    }

    /// Begin one immutable wildcard scan of application-master PIDs.
    ///
    /// OTP's `application_controller` retains rows shaped
    /// `{{application_master, App}, Pid}` in its named public `ac_tab`. This
    /// scan accepts every valid table size and advances under a fixed local
    /// work bound rather than constructing a `match_object/2` result list.
    ///
    /// # Errors
    ///
    /// Returns `AccessDenied` for a private table owned by another process,
    /// `Allocation` if its immutable row cursor cannot reserve storage, or
    /// `Projection` if directory resolution or backend cursor creation fails
    /// its invariant. An absent `ac_tab` returns `None`.
    pub fn begin_ac_tab_application_masters(
        &self,
        reader: &Pid,
    ) -> Result<Option<ResidentAcTabApplicationMasters>, ResidentAcTabHostQueryRejection> {
        let table = match self.resolve_name(&Atom::known("ac_tab")) {
            ResidentEtsTableLookup::Live(table) => table,
            ResidentEtsTableLookup::Missing => return Ok(None),
            _ => return Err(ResidentAcTabHostQueryRejection::Projection),
        };
        if table.access() == AccessMode::Private && table.owner() != *reader {
            return Err(ResidentAcTabHostQueryRejection::AccessDenied);
        }
        let rows = match &table.storage {
            ResidentEtsTableStorage::Hash(store) => {
                ResidentEtsBinaryInfoSource::Hash(store.snapshot().begin_objects(false).map_err(
                    |error| match error {
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    },
                )?)
            }
            ResidentEtsTableStorage::Ordered(store) => ResidentEtsBinaryInfoSource::Ordered(
                store
                    .snapshot()
                    .begin_objects(false)
                    .map_err(|error| match error {
                        crate::ResidentEtsOrderedRejection::Allocation => {
                            ResidentAcTabHostQueryRejection::Allocation
                        }
                        _ => ResidentAcTabHostQueryRejection::Projection,
                    })?,
            ),
        };
        Ok(Some(ResidentAcTabApplicationMasters {
            rows,
            current: None,
            terminal: false,
        }))
    }

    /// Classify a reference and optional resident magic payload.
    #[must_use]
    pub fn classify_tid(
        &self,
        identity: &Ref,
        payload: Option<&MagicPayload>,
    ) -> ResidentEtsTidClass {
        if identity.local_parts(&self.vm).is_none() {
            return ResidentEtsTidClass::ForeignReference;
        }
        let Some(payload) = payload else {
            return ResidentEtsTidClass::OrdinaryReference;
        };
        let Some(marker) = payload.downcast_ref::<ResidentEtsTidPayload>() else {
            return ResidentEtsTidClass::OrdinaryReference;
        };
        match self
            .references
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(identity)
            .copied()
        {
            Some(table) if table == marker.table => ResidentEtsTidClass::Live(table),
            Some(_) => ResidentEtsTidClass::Invariant,
            None => ResidentEtsTidClass::Stale(marker.table),
        }
    }

    /// Resolve a payload-bearing anonymous table identity.
    #[must_use]
    pub fn resolve_tid(
        &self,
        identity: &Ref,
        payload: Option<&MagicPayload>,
    ) -> ResidentEtsTableLookup {
        match self.classify_tid(identity, payload) {
            ResidentEtsTidClass::Live(id) => match self.tables().get(&id).cloned() {
                Some(table) => ResidentEtsTableLookup::Live(table),
                None => ResidentEtsTableLookup::Invariant,
            },
            ResidentEtsTidClass::Stale(_) => ResidentEtsTableLookup::Missing,
            ResidentEtsTidClass::OrdinaryReference => ResidentEtsTableLookup::InvalidReference,
            ResidentEtsTidClass::ForeignReference => ResidentEtsTableLookup::Foreign,
            ResidentEtsTidClass::Invariant => ResidentEtsTableLookup::Invariant,
        }
    }

    /// Publish one hash mutation against the exact indexed table.
    /// Success returns displaced storage for retirement after the resident lease.
    ///
    /// # Errors
    /// Returns the complete mutation for a missing or different table, stale
    /// object generation, exhausted generation, or structural refusal.
    ///
    /// # Panics
    /// Panics if the table publication lock is poisoned.
    pub fn commit_hash_mutation(
        &self,
        table: &Arc<ResidentEtsTable>,
        mutation: crate::ResidentEtsHashPreparedTableMutation,
    ) -> Result<
        (
            crate::ResidentEtsHashCommitOutcome,
            ResidentEtsClearRetirement,
        ),
        (
            crate::ResidentEtsHashPreparedTableMutation,
            ResidentEtsClearRejection,
        ),
    > {
        let tables = self.tables();
        let Some(current) = tables.get(&table.id()) else {
            return Err((mutation, ResidentEtsClearRejection::Missing));
        };
        if !Arc::ptr_eq(current, table) {
            return Err((mutation, ResidentEtsClearRejection::Invariant));
        }
        let ResidentEtsTableStorage::Hash(storage) = &table.storage else {
            return Err((mutation, ResidentEtsClearRejection::Invariant));
        };
        storage
            .commit_retaining_version(mutation)
            .map(|(outcome, retired)| (outcome, ResidentEtsClearRetirement::Hash(retired)))
            .map_err(|failure| {
                let (mutation, reason) = failure.into_parts();
                let rejection = match reason {
                    crate::ResidentEtsSetCommitRejection::StalePublication => {
                        ResidentEtsClearRejection::StalePublication
                    }
                    crate::ResidentEtsSetCommitRejection::SystemLimit => {
                        ResidentEtsClearRejection::SystemLimit
                    }
                    crate::ResidentEtsSetCommitRejection::Invariant => {
                        ResidentEtsClearRejection::Invariant
                    }
                };
                (mutation, rejection)
            })
    }

    /// Publish one ordered mutation against the exact indexed table.
    /// Success returns displaced storage for retirement after the resident lease.
    ///
    /// # Errors
    /// Returns the complete mutation for a missing or different table, stale
    /// object generation, exhausted generation, or structural refusal.
    ///
    /// # Panics
    /// Panics if the table publication lock is poisoned.
    pub fn commit_ordered_mutation(
        &self,
        table: &Arc<ResidentEtsTable>,
        mutation: crate::ResidentEtsOrderedTableMutation,
    ) -> Result<
        (
            crate::ResidentEtsOrderedCommitOutcome,
            ResidentEtsClearRetirement,
        ),
        (
            crate::ResidentEtsOrderedTableMutation,
            ResidentEtsClearRejection,
        ),
    > {
        let tables = self.tables();
        let Some(current) = tables.get(&table.id()) else {
            return Err((mutation, ResidentEtsClearRejection::Missing));
        };
        if !Arc::ptr_eq(current, table) {
            return Err((mutation, ResidentEtsClearRejection::Invariant));
        }
        let ResidentEtsTableStorage::Ordered(storage) = &table.storage else {
            return Err((mutation, ResidentEtsClearRejection::Invariant));
        };
        storage
            .commit_retaining_version(mutation)
            .map(|(outcome, retired)| (outcome, ResidentEtsClearRetirement::Ordered(retired)))
            .map_err(|failure| {
                let (mutation, reason) = failure.into_parts();
                let rejection = match reason {
                    crate::ResidentEtsOrderedRejection::StalePublication => {
                        ResidentEtsClearRejection::StalePublication
                    }
                    crate::ResidentEtsOrderedRejection::SystemLimit => {
                        ResidentEtsClearRejection::SystemLimit
                    }
                    crate::ResidentEtsOrderedRejection::Allocation
                    | crate::ResidentEtsOrderedRejection::Invariant => {
                        ResidentEtsClearRejection::Invariant
                    }
                };
                (mutation, rejection)
            })
    }

    /// Prepare an empty replacement while retaining the exact live source.
    /// No object or directory publication changes during preparation.
    ///
    /// # Errors
    /// Returns the original table when it is missing or belongs to another owner.
    pub fn prepare_clear(
        &self,
        table: Arc<ResidentEtsTable>,
    ) -> Result<ResidentEtsPreparedClear, (Arc<ResidentEtsTable>, ResidentEtsClearRejection)> {
        self.with_ets_scope(|| self.prepare_clear_in_ets_scope(table))
    }

    fn prepare_clear_in_ets_scope(
        &self,
        table: Arc<ResidentEtsTable>,
    ) -> Result<ResidentEtsPreparedClear, (Arc<ResidentEtsTable>, ResidentEtsClearRejection)> {
        {
            let tables = self.tables();
            let Some(current) = tables.get(&table.id()) else {
                return Err((table, ResidentEtsClearRejection::Missing));
            };
            if !Arc::ptr_eq(current, &table) {
                return Err((table, ResidentEtsClearRejection::Invariant));
            }
        }
        let version = match &table.storage {
            ResidentEtsTableStorage::Hash(storage) => {
                let snapshot = storage.snapshot();
                let replacement = if snapshot.fixed() {
                    None
                } else {
                    Some(dreamvm_term::ResidentEtsHashStoreVersion::new(
                        self.vm.clone(),
                    ))
                };
                ResidentEtsClearVersion::Hash {
                    snapshot,
                    replacement,
                    transform: None,
                    source: None,
                }
            }
            ResidentEtsTableStorage::Ordered(storage) => ResidentEtsClearVersion::Ordered {
                snapshot: storage.snapshot(),
                replacement: Some(crate::ResidentEtsOrderedStoreVersion::new(self.vm.clone())),
            },
        };
        Ok(ResidentEtsPreparedClear { table, version })
    }

    /// Advance fixed-table clear preparation without publishing or changing counts.
    /// Unfixed and ordered clears are already prepared and return immediately.
    ///
    /// # Errors
    /// Returns typed scratch or storage refusal, retaining the receipt for retry.
    ///
    /// # Panics
    /// Panics if a completed transform loses its admitted version pair.
    pub fn advance_clear(
        &self,
        receipt: &mut ResidentEtsPreparedClear,
        budget: usize,
    ) -> Result<bool, dreamvm_term::ResidentEtsSetStoreRejection> {
        self.with_ets_scope(|| self.advance_clear_in_ets_scope(receipt, budget))
    }

    fn advance_clear_in_ets_scope(
        &self,
        receipt: &mut ResidentEtsPreparedClear,
        budget: usize,
    ) -> Result<bool, dreamvm_term::ResidentEtsSetStoreRejection> {
        let ResidentEtsClearVersion::Hash {
            snapshot,
            replacement,
            transform,
            source,
        } = &mut receipt.version
        else {
            return Ok(true);
        };
        if replacement.is_some() {
            return Ok(true);
        }
        if budget == 0 {
            return Ok(false);
        }
        if transform.is_none() {
            *transform = Some(snapshot.clear_transform()?);
            return Ok(false);
        }
        if !transform
            .as_mut()
            .expect("clear transform retains admission")
            .resume(budget)?
        {
            return Ok(false);
        }
        let completed = transform
            .take()
            .expect("completed clear retains its transform");
        let (successor, original) = match completed.into_versions() {
            Ok(versions) => versions,
            Err(_) => unreachable!("completed clear withdraws both versions"),
        };
        *replacement = Some(successor);
        *source = Some(original);
        Ok(true)
    }

    /// Publish an empty version after exact directory and object-generation checks.
    /// The receipt remains owned on every refusal; a success returns displaced
    /// storage for cleanup after the caller's resident lease ends.
    ///
    /// # Errors
    /// Returns a typed missing, stale, exhausted, or structural rejection.
    pub fn commit_clear(
        &self,
        receipt: &mut ResidentEtsPreparedClear,
    ) -> Result<ResidentEtsClearRetirement, ResidentEtsClearRejection> {
        let tables = self.tables();
        let Some(current) = tables.get(&receipt.table.id()) else {
            return Err(ResidentEtsClearRejection::Missing);
        };
        if !Arc::ptr_eq(current, &receipt.table) {
            return Err(ResidentEtsClearRejection::Invariant);
        }
        match (&receipt.table.storage, &mut receipt.version) {
            (
                ResidentEtsTableStorage::Hash(storage),
                ResidentEtsClearVersion::Hash {
                    snapshot,
                    replacement,
                    ..
                },
            ) => storage
                .commit_clear(snapshot, replacement)
                .map(ResidentEtsClearRetirement::Hash)
                .map_err(|reason| match reason {
                    crate::ResidentEtsSetCommitRejection::StalePublication => {
                        ResidentEtsClearRejection::StalePublication
                    }
                    crate::ResidentEtsSetCommitRejection::SystemLimit => {
                        ResidentEtsClearRejection::SystemLimit
                    }
                    crate::ResidentEtsSetCommitRejection::Invariant => {
                        ResidentEtsClearRejection::Invariant
                    }
                }),
            (
                ResidentEtsTableStorage::Ordered(storage),
                ResidentEtsClearVersion::Ordered {
                    snapshot,
                    replacement,
                },
            ) => storage
                .commit_clear(snapshot, replacement)
                .map(ResidentEtsClearRetirement::Ordered)
                .map_err(|reason| match reason {
                    crate::ResidentEtsOrderedRejection::StalePublication => {
                        ResidentEtsClearRejection::StalePublication
                    }
                    crate::ResidentEtsOrderedRejection::SystemLimit => {
                        ResidentEtsClearRejection::SystemLimit
                    }
                    crate::ResidentEtsOrderedRejection::Allocation
                    | crate::ResidentEtsOrderedRejection::Invariant => {
                        ResidentEtsClearRejection::Invariant
                    }
                }),
            _ => Err(ResidentEtsClearRejection::Invariant),
        }
    }

    /// Qualify an exact live table before allocation-free removal.
    ///
    /// # Errors
    ///
    /// Returns the original table with `Missing` if it is no longer indexed,
    /// or `Invariant` if its identity indexes a different table owner.
    pub fn prepare_delete(
        &self,
        table: Arc<ResidentEtsTable>,
    ) -> Result<ResidentEtsDeleteReceipt, (Arc<ResidentEtsTable>, ResidentEtsTableLookup)> {
        let tables = self.tables();
        let Some(current) = tables.get(&table.id()) else {
            return Err((table, ResidentEtsTableLookup::Missing));
        };
        if !Arc::ptr_eq(current, &table) {
            return Err((table, ResidentEtsTableLookup::Invariant));
        }
        drop(tables);
        Ok(ResidentEtsDeleteReceipt { table })
    }

    /// Atomically remove one exact live table from every directory index.
    ///
    /// # Errors
    ///
    /// Returns the exact receipt with `Missing` if its table was removed, or
    /// `Invariant` if its table or directory indexes disagree or the directory
    /// generation is exhausted. Rejection leaves every index unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the checked table disappears while all directory write locks
    /// are held, which violates the private publication invariant.
    pub fn commit_delete(
        &self,
        receipt: ResidentEtsDeleteReceipt,
    ) -> Result<Arc<ResidentEtsTable>, ResidentEtsDeleteFailure> {
        let reject = |receipt, reason| ResidentEtsDeleteFailure { receipt, reason };
        let mut tables = self.tables_mut();
        let mut names = self
            .names
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut references = self
            .references
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut generation = self
            .directory_generation
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(next_generation) = generation.checked_add(1) else {
            return Err(reject(receipt, ResidentEtsTableLookup::Invariant));
        };
        let Some(current) = tables.get(&receipt.table.id()) else {
            return Err(reject(receipt, ResidentEtsTableLookup::Missing));
        };
        if !Arc::ptr_eq(current, &receipt.table)
            || references.get(receipt.table.tid.identity()) != Some(&receipt.table.id())
            || (receipt.table.options.named_table
                && names.get(&receipt.table.name()) != Some(&receipt.table.id()))
        {
            return Err(reject(receipt, ResidentEtsTableLookup::Invariant));
        }
        let table = tables
            .remove(&receipt.table.id())
            .expect("the exact checked table remains present under all directory locks");
        references.remove(table.tid.identity());
        if table.options.named_table {
            names.remove(&table.name());
        }
        *generation = next_generation;
        Ok(table)
    }

    /// Settle every selected table owned by one exiting process.
    ///
    /// Tables whose configured heir is still resident transfer before their
    /// optional `ETS-TRANSFER` event is returned. Tables without a live heir
    /// are removed atomically from every directory index. The result order is
    /// ascending table identity, a deterministic refinement of OTP's
    /// unspecified cross-table exit order.
    ///
    /// The liveness callback is evaluated while the directory write claim is
    /// held. A concurrent heir exit that reaches this directory afterward
    /// therefore observes and settles the transferred table itself.
    ///
    /// # Panics
    ///
    /// Panics when the directory generation is exhausted, or an indexed table
    /// changes identity or owner
    /// while the registry's exclusive directory claim is held. Each case is a
    /// private registry invariant failure rather than a caller error.
    pub fn handle_owner_exit(
        &self,
        owner: &Pid,
        mut heir_is_live: impl FnMut(&Pid) -> bool,
    ) -> ResidentEtsOwnerExitBatch {
        if owner.local_parts(&self.vm).is_none() {
            return ResidentEtsOwnerExitBatch {
                transfers: Vec::new(),
                retired: Vec::new(),
            };
        }

        let mut tables = self.tables_mut();
        let mut owned = tables
            .values()
            .filter(|table| table.owned_by(owner))
            .cloned()
            .collect::<Vec<_>>();
        owned.sort_unstable_by_key(|table| table.id().0);
        if owned.is_empty() {
            return ResidentEtsOwnerExitBatch {
                transfers: Vec::new(),
                retired: Vec::new(),
            };
        }

        let mut names = self
            .names
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut references = self
            .references
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut generation = self
            .directory_generation
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next_generation = generation
            .checked_add(1)
            .expect("the selected ETS directory generation must not wrap");
        let mut transfers = Vec::with_capacity(owned.len());
        let mut retired = Vec::with_capacity(owned.len());

        for table in owned {
            let current = tables
                .get(&table.id())
                .expect("an owner-exit snapshot remains indexed under the directory claim");
            assert!(
                Arc::ptr_eq(current, &table),
                "an owner-exit snapshot retains the exact indexed table"
            );
            let mut metadata = table
                .metadata
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(
                metadata.owner, *owner,
                "an owner-exit snapshot retains its exact process owner"
            );
            let live_heir = metadata
                .heir
                .as_ref()
                .filter(|(heir, _)| heir_is_live(heir))
                .cloned();
            if let Some((heir, data)) = live_heir {
                metadata.owner = heir.clone();
                drop(metadata);
                if let Some(data) = data {
                    transfers.push(ResidentEtsOwnerTransfer {
                        recipient: heir,
                        handle: table.public_handle(),
                        previous_owner: owner.clone(),
                        data,
                    });
                }
                continue;
            }
            drop(metadata);

            let removed = tables
                .remove(&table.id())
                .expect("the exact checked owner-exit table remains indexed");
            assert!(
                Arc::ptr_eq(&removed, &table),
                "owner-exit removal returns its exact table"
            );
            assert_eq!(
                references.remove(table.tid.identity()),
                Some(table.id()),
                "owner-exit removal clears the exact anonymous identity"
            );
            if table.options.named_table {
                assert_eq!(
                    names.remove(&table.name()),
                    Some(table.id()),
                    "owner-exit removal clears the exact public name"
                );
            }
            retired.push(removed);
        }
        *generation = next_generation;
        ResidentEtsOwnerExitBatch { transfers, retired }
    }

    /// Retire every table owned by one process after committed immediate halt.
    ///
    /// OTP suppresses heir transfer once global halt has committed. This
    /// operation removes each matching table from the table, name, and
    /// reference directories without constructing an `ETS-TRANSFER` event.
    /// Each exact table owner is handed to `retire` after its indexes are gone;
    /// a retirement panic is retained while later tables continue closing.
    ///
    /// Callers may use this only after the shared whole-VM `Immediate` halt
    /// becomes authoritative, through `HaltCalled` or an explicit global halt
    /// request. It is not an authority for ordinary scheduler-local teardown
    /// or init/drain shutdown. Ordinary process exit must use
    /// [`Self::handle_owner_exit`] so a live heir still receives ownership.
    ///
    /// # Panics
    ///
    /// Panics if the directory generation is exhausted or an indexed table,
    /// reference, or name disappears or changes under the exclusive directory
    /// locks. These are private registry invariant failures; a retirement
    /// callback panic is caught and returned as an incident.
    pub fn shutdown_owner_without_heir(
        &self,
        owner: &Pid,
        mut retire: impl FnMut(Arc<ResidentEtsTable>),
    ) -> Option<Box<dyn std::any::Any + Send>> {
        owner.local_parts(&self.vm)?;

        let mut first_incident = None;
        loop {
            let table = {
                let mut tables = self.tables_mut();
                let Some(id) = tables
                    .iter()
                    .find_map(|(id, table)| table.owned_by(owner).then_some(*id))
                else {
                    break;
                };
                let mut names = self
                    .names
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut references = self
                    .references
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut generation = self
                    .directory_generation
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let next_generation = generation
                    .checked_add(1)
                    .expect("the selected ETS directory generation must not wrap");
                let table = tables
                    .remove(&id)
                    .expect("the shutdown owner scan retains one indexed table");
                assert_eq!(
                    references.remove(table.tid.identity()),
                    Some(table.id()),
                    "shutdown removal clears the exact anonymous identity"
                );
                if table.options.named_table {
                    assert_eq!(
                        names.remove(&table.name()),
                        Some(table.id()),
                        "shutdown removal clears the exact public name"
                    );
                }
                *generation = next_generation;
                table
            };
            let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                retire(table);
            }));
            if let Err(incident) = retired {
                if first_incident.is_none() {
                    first_incident = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    // A later payload cannot interrupt the remaining owner scan.
                    std::mem::forget(secondary);
                }
            }
        }
        first_incident
    }
}

impl dreamvm_term::MagicReferenceRecovery for ResidentEtsRegistry {
    fn recover_magic_reference(&self, identity: &Ref) -> Option<MagicPayload> {
        identity.local_parts(&self.vm)?;
        // Match directory publication/removal lock order. Clone only the
        // canonical marker, without retaining or reconstructing a table.
        {
            let tables = self.tables();
            let references = self
                .references
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(table) = references.get(identity).and_then(|id| tables.get(id))
                && table.tid.identity() == identity
            {
                return Some(table.tid.payload());
            }
        }
        let owner = {
            let entries = self
                .compiled_specs
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries.get(identity)?.upgrade()
        }?;
        Some(crate::SelectedEtsCompiledMatchSpec::payload(owner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "fixation-exit-presence")]
    mod exit_presence_laws {
        use super::*;

        fn time() -> ResidentEtsFixationTime {
            ResidentEtsFixationTime {
                monotonic: 7,
                timestamp: [0; 3],
            }
        }

        fn fixture(count: usize) -> (ResidentEtsRegistry, Arc<ResidentEtsTable>, Vec<Pid>, Pid) {
            let vm = VmIdentityDomain::new();
            let owner = vm.mint_pid(1, 0).unwrap();
            let fixers = (0..count)
                .map(|index| vm.mint_pid(index as u32 + 2, 0).unwrap())
                .collect();
            let absent = vm.mint_pid(1000, 0).unwrap();
            let registry = ResidentEtsRegistry::new(vm);
            let table = create_table(
                &registry,
                atom("exit_presence_law"),
                owner,
                ResidentEtsCreateOptions {
                    named_table: true,
                    ..Default::default()
                },
            )
            .unwrap();
            (registry, table, fixers, absent)
        }

        fn ready(registry: &ResidentEtsRegistry, receipt: &mut ResidentEtsPreparedFixation) {
            for _ in 0..4096 {
                if registry.advance_fixation(receipt, 1).unwrap() {
                    return;
                }
            }
            panic!("bounded owning fixation law completes")
        }

        fn fix(registry: &ResidentEtsRegistry, table: &Arc<ResidentEtsTable>, caller: &Pid) {
            let mut receipt =
                registry.prepare_fixation(Arc::clone(table), caller.clone(), false, true, time());
            ready(registry, &mut receipt);
            let displaced = registry.commit_fixation(&mut receipt, time()).unwrap();
            drop(displaced);
            receipt.retire().unwrap();
        }

        fn exit_request(
            registry: &ResidentEtsRegistry,
            caller: &Pid,
        ) -> ResidentEtsPreparedFixation {
            let mut scan = registry.begin_fixation_exit(caller.clone()).unwrap();
            let ResidentEtsFixationExitStep::Request(receipt) =
                registry.advance_fixation_exit(&mut scan, 1).unwrap()
            else {
                panic!("one fixed table produces the original exit request")
            };
            scan.retire().unwrap();
            receipt
        }

        #[test]
        fn absent_probe_obeys_zero_and_single_step_budgets_without_replacement_owners() {
            let (registry, table, fixers, absent) = fixture(3);
            for pid in &fixers {
                fix(&registry, &table, pid);
            }
            let before = table.metadata.read().unwrap().fixation.revision;
            let mut receipt = exit_request(&registry, &absent);
            assert!(!registry.advance_fixation(&mut receipt, 0).unwrap());
            assert!(receipt.prepared.is_none());
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            for next in 0..3 {
                let prepared = receipt.prepared.as_ref().unwrap();
                assert_eq!(prepared.next, next);
                assert_eq!(prepared.processes.capacity(), 0);
                assert!(!registry.advance_fixation(&mut receipt, 0).unwrap());
                assert_eq!(receipt.prepared.as_ref().unwrap().next, next);
                assert_eq!(
                    registry.advance_fixation(&mut receipt, 1).unwrap(),
                    next == 2
                );
            }
            let prepared = receipt.prepared.as_ref().unwrap();
            assert!(prepared.ready && !prepared.changed);
            assert!(prepared.processes.is_empty());
            assert_eq!(prepared.processes.capacity(), 0);
            assert!(
                registry
                    .commit_fixation(&mut receipt, time())
                    .unwrap()
                    .is_none()
            );
            let metadata = table.metadata.read().unwrap();
            assert_eq!(metadata.fixation.revision, before);
            assert_eq!(metadata.fixation.total, 3);
            assert_eq!(
                metadata
                    .fixation
                    .processes
                    .iter()
                    .map(|(pid, _)| pid)
                    .collect::<Vec<_>>(),
                fixers.iter().collect::<Vec<_>>()
            );
            drop(metadata);
            receipt.retire().unwrap();
        }

        #[test]
        fn first_middle_last_members_preserve_nested_release_and_original_copy_order() {
            for member in 0..3 {
                let (registry, table, fixers, _) = fixture(3);
                for pid in &fixers {
                    fix(&registry, &table, pid);
                    fix(&registry, &table, pid);
                }
                let mut receipt = exit_request(&registry, &fixers[member]);
                assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
                for _ in 0..=member {
                    assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
                }
                let prepared = receipt.prepared.as_ref().unwrap();
                assert!(matches!(
                    prepared.phase,
                    ResidentEtsFixationPreparationPhase::AdmitCopy
                ));
                assert_eq!(prepared.next, 0);
                assert_eq!(prepared.processes.capacity(), 0);
                assert_eq!(table.metadata.read().unwrap().fixation.total, 6);
                assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
                let prepared = receipt.prepared.as_ref().unwrap();
                assert!(matches!(
                    prepared.phase,
                    ResidentEtsFixationPreparationPhase::Copy
                ));
                assert!(prepared.processes.capacity() >= 3);
                ready(&registry, &mut receipt);
                let displaced = registry.commit_fixation(&mut receipt, time()).unwrap();
                assert!(
                    displaced.is_none(),
                    "other fixers keep the original hash mode"
                );
                let metadata = table.metadata.read().unwrap();
                assert_eq!(metadata.fixation.total, 4);
                assert_eq!(
                    metadata.fixation.processes,
                    fixers
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| *index != member)
                        .map(|(_, pid)| (pid.clone(), 2))
                        .collect::<Vec<_>>()
                );
                drop(metadata);
                assert_eq!(receipt.retired_processes.len(), 3);
                receipt.retire().unwrap();
            }
        }

        #[test]
        fn changed_probe_and_ready_absence_keep_original_stale_retry_authority() {
            let (registry, table, fixers, absent) = fixture(3);
            for pid in &fixers {
                fix(&registry, &table, pid);
            }
            let mut receipt = exit_request(&registry, &absent);
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            fix(&registry, &table, &fixers[0]);
            assert_eq!(
                registry.advance_fixation(&mut receipt, 1),
                Err(ResidentEtsFixationRejection::Stale)
            );
            let mut retry = receipt.retry_request();
            assert!(retry.prepared.is_none());
            receipt.retire().unwrap();
            ready(&registry, &mut retry);
            fix(&registry, &table, &fixers[1]);
            assert!(matches!(
                registry.commit_fixation(&mut retry, time()),
                Err(ResidentEtsFixationRejection::Stale)
            ));
            let mut retry_again = retry.retry_request();
            retry.retire().unwrap();
            ready(&registry, &mut retry_again);
            assert!(
                registry
                    .commit_fixation(&mut retry_again, time())
                    .unwrap()
                    .is_none()
            );
            assert_eq!(table.metadata.read().unwrap().fixation.total, 5);
            retry_again.retire().unwrap();
        }

        #[test]
        fn member_admits_copy_before_original_copy_revision_refusal() {
            let (registry, table, fixers, _) = fixture(1);
            fix(&registry, &table, &fixers[0]);
            let mut receipt = exit_request(&registry, &fixers[0]);
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            fix(&registry, &table, &fixers[0]);
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            assert!(receipt.prepared.as_ref().unwrap().processes.capacity() >= 1);
            assert_eq!(
                registry.advance_fixation(&mut receipt, 1),
                Err(ResidentEtsFixationRejection::Stale)
            );
            assert_eq!(table.metadata.read().unwrap().fixation.total, 2);
            receipt.retire().unwrap();
        }

        #[test]
        fn no_op_cannot_commit_to_deleted_or_same_name_replacement_table() {
            let (registry, table, fixers, absent) = fixture(1);
            fix(&registry, &table, &fixers[0]);
            let mut receipt = exit_request(&registry, &absent);
            ready(&registry, &mut receipt);
            remove_table(&registry, Arc::clone(&table)).unwrap();
            let replacement = create_table(
                &registry,
                table.name(),
                table.owner(),
                ResidentEtsCreateOptions {
                    named_table: true,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_ne!(replacement.id(), table.id());
            assert!(matches!(
                registry.commit_fixation(&mut receipt, time()),
                Err(ResidentEtsFixationRejection::Badarg)
            ));
            assert_eq!(replacement.metadata.read().unwrap().fixation.total, 0);
            receipt.retire().unwrap();
            let foreign = VmIdentityDomain::new().mint_pid(9, 0).unwrap();
            assert!(matches!(
                registry.begin_fixation_exit(foreign),
                Err(ResidentEtsFixationRejection::Badarg)
            ));
        }

        #[test]
        fn final_nested_member_release_purges_real_deleted_hash_anchor() {
            let (registry, table, fixers, _) = fixture(1);
            let hash = table.hash().unwrap();
            let mutation = hash
                .snapshot()
                .query(0x71)
                .unwrap()
                .prepare_missing_insert(
                    OwnedTerm::portable_small(7).unwrap(),
                    vec![OwnedTerm::portable_small(71).unwrap()],
                    0,
                )
                .unwrap_or_else(|_| panic!("real lower insertion prepares"));
            hash.commit(mutation)
                .unwrap_or_else(|_| panic!("real lower insertion commits"));
            for _ in 0..3 {
                fix(&registry, &table, &fixers[0]);
            }
            let mutation = hash
                .snapshot()
                .query(0x71)
                .unwrap()
                .select(0)
                .unwrap()
                .prepare_remove()
                .unwrap_or_else(|_| panic!("fixed removal prepares"));
            hash.commit(mutation)
                .unwrap_or_else(|_| panic!("fixed removal commits"));
            let old = hash.snapshot();
            assert!(old.fixed());
            assert_eq!(old.object_count(), 0);
            // Logical key counts exclude deleted seats; inspect the retained
            // physical bucket to prove this is an actual fixed anchor.
            assert_eq!(old.key_count(), 0);
            assert_eq!(old.statistics().kept_items, 1);
            let anchor = old.query(0x71).unwrap();
            assert_eq!(anchor.candidate_count(), 1);
            let candidate = anchor.candidate(0).unwrap().unwrap();
            assert_eq!(candidate.key.as_portable_small(), Some(7));
            assert_eq!(candidate.object_count, 0);
            let mut receipt = exit_request(&registry, &fixers[0]);
            ready(&registry, &mut receipt);
            let displaced = registry.commit_fixation(&mut receipt, time()).unwrap();
            assert!(displaced.is_some());
            assert_eq!(table.metadata.read().unwrap().fixation.total, 0);
            assert!(!hash.snapshot().fixed());
            assert_eq!(hash.snapshot().key_count(), 0);
            assert_eq!(hash.snapshot().statistics().kept_items, 0);
            assert_eq!(hash.snapshot().query(0x71).unwrap().candidate_count(), 0);
            assert_eq!(
                old.statistics().kept_items,
                1,
                "accepted original source survives publication"
            );
            assert_eq!(old.query(0x71).unwrap().candidate_count(), 1);
            assert_eq!(
                old.query(0x71)
                    .unwrap()
                    .candidate(0)
                    .unwrap()
                    .unwrap()
                    .key
                    .as_portable_small(),
                Some(7)
            );
            assert!(
                table.metadata.try_write().is_ok(),
                "postlease retirement holds no metadata guard"
            );
            drop(displaced);
            receipt.retire().unwrap();
            drop(old);
        }
    }

    #[test]
    fn panic_snapshot_skips_ets_when_directory_writer_is_held() {
        let registry = ResidentEtsRegistry::new(VmIdentityDomain::new());
        let _writer = registry.tables.write().unwrap();
        assert!(matches!(
            registry.try_snapshot_host_table_infos(None),
            Err(ResidentEtsTryHostSnapshotFailure::Busy)
        ));
    }

    fn atom(name: &str) -> Atom {
        name.parse().unwrap()
    }

    fn create_table(
        registry: &ResidentEtsRegistry,
        name: Atom,
        owner: Pid,
        options: ResidentEtsCreateOptions,
    ) -> Result<Arc<ResidentEtsTable>, ResidentEtsCreateFailure> {
        let prepared = registry
            .prepare_create(ResidentEtsCreateRequest::new(name, owner, options))
            .map_err(|failure| failure.into_parts().1)?;
        registry
            .commit_create(prepared)
            .map_err(|failure| failure.into_parts().1)
    }

    fn remove_table(
        registry: &ResidentEtsRegistry,
        table: Arc<ResidentEtsTable>,
    ) -> Result<Arc<ResidentEtsTable>, ResidentEtsTableLookup> {
        let receipt = registry
            .prepare_delete(table)
            .map_err(|failure| failure.1)?;
        registry
            .commit_delete(receipt)
            .map_err(|failure| failure.into_parts().1)
    }

    #[test]
    fn ac_tab_master_scan_keeps_compound_application_wildcard() {
        use dreamvm_term::{
            PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
            TermBuildRootMap, VmIdentityRuntimeOwner,
        };

        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
        let atoms = dreamvm_atom_table::AtomTable::new(128);
        let master = vm.mint_pid(7, 0).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let tag = builder.atom(atom("application_master"))?;
            let app_tag = builder.atom(atom("compound_app"))?;
            let app_number = builder.small(17)?;
            let app = builder.tuple(&[app_tag, app_number])?;
            let key = builder.tuple(&[tag, app])?;
            let pid = builder.pid(master.clone())?;
            let row = builder.tuple(&[key, pid])?;
            builder.select_result(row)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom: Atom| atoms.intern(atom.as_str()),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let row = heap
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let object = heap
            .detach_term(&lease, row.exported_root)
            .unwrap()
            .into_owned()
            .unwrap();
        let key = object
            .clone()
            .select_same_backing_roles(Box::new([OwnedTermRolePath::root()
                .tuple_field(0)
                .unwrap()]))
            .unwrap()
            .into_roles()
            .pop()
            .unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("ac_tab"),
            master.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                access: AccessMode::Public,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let route = table.hash().unwrap().snapshot().query(7).unwrap();
        let mutation = route
            .prepare_missing_insert(key, vec![object], 0)
            .unwrap_or_else(|_| panic!("the vacant hash route accepts the test row"));
        table
            .hash()
            .unwrap()
            .commit(mutation)
            .unwrap_or_else(|_| panic!("the prepared hash insertion commits"));

        let mut scan = registry
            .begin_ac_tab_application_masters(&master)
            .unwrap()
            .unwrap();
        let mut found = Vec::new();
        for _ in 0..16 {
            match scan.advance().unwrap() {
                ResidentAcTabApplicationMastersStep::Pending => {}
                ResidentAcTabApplicationMastersStep::Master(pid) => found.push(pid),
                ResidentAcTabApplicationMastersStep::End => break,
            }
        }
        assert_eq!(found, vec![master]);
        assert!(matches!(
            scan.advance(),
            Err(ResidentAcTabHostQueryRejection::Terminal)
        ));
    }

    #[test]
    fn owner_exit_transfers_in_table_order_and_removes_unheired_tables() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let first = create_table(
            &registry,
            atom("first_transfer"),
            owner.clone(),
            ResidentEtsCreateOptions {
                heir: Some((
                    heir.clone(),
                    Some(OwnedTerm::portable_atom(atom("first_data"))),
                )),
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let silent = create_table(
            &registry,
            atom("silent_transfer"),
            owner.clone(),
            ResidentEtsCreateOptions {
                heir: Some((heir.clone(), None)),
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let named = create_table(
            &registry,
            atom("named_transfer"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                heir: Some((
                    heir.clone(),
                    Some(OwnedTerm::portable_atom(atom("named_data"))),
                )),
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let removed = create_table(
            &registry,
            atom("removed_on_exit"),
            owner.clone(),
            ResidentEtsCreateOptions::default(),
        )
        .unwrap();
        let ResidentEtsPublicHandle::Anonymous(removed_tid) = removed.public_handle() else {
            panic!("an anonymous table must expose its magic-reference handle")
        };

        let (transfers, retired) = registry
            .handle_owner_exit(&owner, |candidate| candidate == &heir)
            .into_parts();
        assert_eq!(transfers.len(), 2);
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &removed));
        assert_eq!(first.owner(), heir);
        assert_eq!(silent.owner(), heir);
        assert_eq!(named.owner(), heir);
        assert!(matches!(
            registry.resolve_tid(removed_tid.identity(), Some(&removed_tid.payload())),
            ResidentEtsTableLookup::Missing
        ));

        let mut transfers = transfers.into_iter();
        let (recipient, handle, previous_owner, data) = transfers
            .next()
            .expect("the first explicit transfer remains ordered")
            .into_parts();
        assert_eq!(recipient, heir);
        assert_eq!(previous_owner, owner);
        assert!(
            matches!(handle, ResidentEtsPublicHandle::Anonymous(tid) if tid.table() == first.id())
        );
        assert_eq!(data.as_portable_atom(), Some(&atom("first_data")));

        let (recipient, handle, previous_owner, data) = transfers
            .next()
            .expect("the named explicit transfer remains ordered")
            .into_parts();
        assert_eq!(recipient, heir);
        assert_eq!(previous_owner, owner);
        assert!(matches!(
            handle,
            ResidentEtsPublicHandle::Named(name) if name == atom("named_transfer")
        ));
        assert_eq!(data.as_portable_atom(), Some(&atom("named_data")));
        assert!(transfers.next().is_none());
    }

    #[test]
    fn owner_exit_destroys_tables_whose_configured_heir_disappeared() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("dead_heir"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                heir: Some((
                    heir,
                    Some(OwnedTerm::portable_atom(atom("unpublished_data"))),
                )),
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();

        let (transfers, retired) = registry.handle_owner_exit(&owner, |_| false).into_parts();
        assert!(transfers.is_empty());
        assert_eq!(retired.len(), 1);
        assert!(Arc::ptr_eq(&retired[0], &table));
        assert!(matches!(
            registry.resolve_name(&table.name()),
            ResidentEtsTableLookup::Missing
        ));
    }

    #[test]
    fn whole_vm_shutdown_retires_heired_tables_without_transfer() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let named = create_table(
            &registry,
            atom("halt_named"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                heir: Some((
                    heir.clone(),
                    Some(OwnedTerm::portable_atom(atom("halt_data"))),
                )),
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let anonymous = create_table(
            &registry,
            atom("halt_anonymous"),
            owner.clone(),
            ResidentEtsCreateOptions {
                heir: Some((heir, None)),
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let ResidentEtsPublicHandle::Anonymous(anonymous_tid) = anonymous.public_handle() else {
            panic!("the shutdown fixture retains an anonymous ETS tid")
        };

        let mut retired = Vec::new();
        let incident = registry.shutdown_owner_without_heir(&owner, |table| retired.push(table));

        assert!(incident.is_none());
        assert_eq!(retired.len(), 2);
        assert!(retired.iter().all(|table| table.owner() == owner));
        assert_eq!(registry.table_count(), 0);
        assert!(matches!(
            registry.resolve_name(&named.name()),
            ResidentEtsTableLookup::Missing
        ));
        assert!(matches!(
            registry.resolve_tid(anonymous_tid.identity(), Some(&anonymous_tid.payload())),
            ResidentEtsTableLookup::Missing
        ));
    }

    #[test]
    fn whole_vm_shutdown_releases_directory_locks_before_each_retirement() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let first = create_table(
            &registry,
            atom("halt_reentrant_first"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let second = create_table(
            &registry,
            atom("halt_reentrant_second"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();

        let mut calls = 0usize;
        let incident = registry.shutdown_owner_without_heir(&owner, |table| {
            calls += 1;
            assert!(registry.table_count() < 2);
            assert!(matches!(
                registry.resolve_name(&table.name()),
                ResidentEtsTableLookup::Missing
            ));
            if calls == 1 {
                panic!("injected reentrant shutdown retirement");
            }
            drop(table);
        });

        assert!(incident.is_some());
        assert_eq!(calls, 2);
        assert_eq!(registry.table_count(), 0);
        assert!(matches!(
            registry.resolve_name(&first.name()),
            ResidentEtsTableLookup::Missing
        ));
        assert!(matches!(
            registry.resolve_name(&second.name()),
            ResidentEtsTableLookup::Missing
        ));
    }

    #[test]
    fn registry_keeps_vm_identity_and_distinguishes_stale_tid() {
        let vm = VmIdentityDomain::new();
        let other = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm.clone());
        let table = create_table(
            &registry,
            atom("selected_set"),
            owner,
            ResidentEtsCreateOptions::default(),
        )
        .unwrap();
        let ResidentEtsPublicHandle::Anonymous(tid) = table.public_handle() else {
            panic!("unnamed table must return a tid")
        };
        assert!(matches!(
            registry.resolve_tid(tid.identity(), Some(&tid.payload)),
            ResidentEtsTableLookup::Live(_)
        ));
        remove_table(&registry, Arc::clone(&table)).unwrap();
        assert_eq!(
            registry.classify_tid(tid.identity(), Some(&tid.payload)),
            ResidentEtsTidClass::Stale(table.id())
        );
        assert!(matches!(
            registry.resolve_tid(tid.identity(), Some(&tid.payload)),
            ResidentEtsTableLookup::Missing
        ));

        let foreign = other.mint_ref([1, 0, 0]).unwrap();
        assert_eq!(
            registry.classify_tid(&foreign, None),
            ResidentEtsTidClass::ForeignReference
        );
        assert!(matches!(
            registry.resolve_tid(&foreign, None),
            ResidentEtsTableLookup::Foreign
        ));
        let ordinary = vm.mint_ref([2, 0, 0]).unwrap();
        assert!(matches!(
            registry.resolve_tid(&ordinary, None),
            ResidentEtsTableLookup::InvalidReference
        ));
    }

    #[test]
    fn named_publication_is_atomic_and_vm_qualified() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let foreign = VmIdentityDomain::new().mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let options = ResidentEtsCreateOptions {
            named_table: true,
            ..ResidentEtsCreateOptions::default()
        };
        let table = create_table(&registry, atom("named_selected"), owner, options).unwrap();
        assert!(matches!(
            registry.resolve_name(&table.name()),
            ResidentEtsTableLookup::Live(_)
        ));
        assert!(matches!(
            create_table(
                &registry,
                atom("foreign_selected"),
                foreign,
                ResidentEtsCreateOptions::default(),
            ),
            Err(ResidentEtsCreateFailure::ForeignVm)
        ));
        assert_eq!(registry.table_count(), 1);
    }

    #[test]
    fn every_hash_table_type_selects_the_callback_free_owner() {
        for (ordinal, table_type) in [TableType::Set, TableType::Bag, TableType::DuplicateBag]
            .into_iter()
            .enumerate()
        {
            let vm = VmIdentityDomain::new();
            let owner = vm.mint_pid(1, 0).unwrap();
            let registry = ResidentEtsRegistry::new(vm);
            let table = create_table(
                &registry,
                atom(&format!("hash_kind_{ordinal}")),
                owner,
                ResidentEtsCreateOptions {
                    table_type,
                    ..ResidentEtsCreateOptions::default()
                },
            )
            .unwrap();
            assert_eq!(table.table_type(), table_type);
            assert!(table.hash().is_some());
            assert_eq!(table.hash().unwrap().snapshot().object_count(), 0);
        }
    }

    #[test]
    fn atomic_clear_retains_count_and_refuses_stale_versions() {
        for table_type in [TableType::Set, TableType::OrderedSet] {
            let vm = VmIdentityDomain::new();
            let owner = vm.mint_pid(1, 0).unwrap();
            let registry = ResidentEtsRegistry::new(vm);
            let table = create_table(
                &registry,
                atom("atomic_clear"),
                owner,
                ResidentEtsCreateOptions {
                    table_type,
                    ..ResidentEtsCreateOptions::default()
                },
            )
            .unwrap();
            let key = OwnedTerm::portable_small(1).unwrap();
            let object = OwnedTerm::portable_small(10).unwrap();
            if let Some(hash) = table.hash() {
                let mutation = hash
                    .snapshot()
                    .query(1)
                    .unwrap()
                    .prepare_missing_insert(key, vec![object], 0)
                    .unwrap_or_else(|_| panic!("one absent key prepares"));
                hash.commit(mutation)
                    .unwrap_or_else(|_| panic!("one object publishes"));
            } else {
                let ordered = table.ordered().unwrap();
                let mutation = ordered
                    .snapshot()
                    .query()
                    .prepare_put(key, vec![object])
                    .unwrap_or_else(|_| panic!("one absent ordered key prepares"));
                ordered
                    .commit(mutation)
                    .unwrap_or_else(|_| panic!("one ordered object publishes"));
            }
            let mut accepted = registry
                .prepare_clear(Arc::clone(&table))
                .unwrap_or_else(|_| panic!("the exact indexed table prepares"));
            let mut stale = registry
                .prepare_clear(Arc::clone(&table))
                .unwrap_or_else(|_| panic!("the same version prepares independently"));
            assert_eq!(accepted.object_count(), 1);
            assert_eq!(stale.object_count(), 1);
            assert!(Arc::ptr_eq(&accepted.table, &table));
            assert!(Arc::ptr_eq(&stale.table, &table));
            let table_id = table.id();
            let displaced = registry.commit_clear(&mut accepted).unwrap();
            assert_eq!(
                accepted.object_count(),
                1,
                "the source snapshot remains retained"
            );
            let generation = match (&table.storage, &displaced) {
                (ResidentEtsTableStorage::Hash(hash), ResidentEtsClearRetirement::Hash(old)) => {
                    assert_eq!(old.object_count(), 1);
                    assert_eq!(hash.snapshot().object_count(), 0);
                    hash.snapshot().generation()
                }
                (
                    ResidentEtsTableStorage::Ordered(ordered),
                    ResidentEtsClearRetirement::Ordered(old),
                ) => {
                    assert_eq!(old.object_count(), 1);
                    assert_eq!(ordered.snapshot().object_count(), 0);
                    ordered.snapshot().generation()
                }
                _ => panic!("clear preserves the selected backend"),
            };
            assert!(matches!(
                registry.commit_clear(&mut stale),
                Err(ResidentEtsClearRejection::StalePublication)
            ));
            assert_eq!(stale.object_count(), 1);
            match (&table.storage, &stale.version) {
                (
                    ResidentEtsTableStorage::Hash(hash),
                    ResidentEtsClearVersion::Hash { replacement, .. },
                ) => {
                    assert!(
                        replacement.is_some(),
                        "refusal preserves the unpublished replacement"
                    );
                    assert_eq!(hash.snapshot().object_count(), 0);
                    assert_eq!(hash.snapshot().generation(), generation);
                }
                (
                    ResidentEtsTableStorage::Ordered(ordered),
                    ResidentEtsClearVersion::Ordered { replacement, .. },
                ) => {
                    assert!(
                        replacement.is_some(),
                        "refusal preserves the unpublished replacement"
                    );
                    assert_eq!(ordered.snapshot().object_count(), 0);
                    assert_eq!(ordered.snapshot().generation(), generation);
                }
                _ => panic!("refusal preserves the selected backend"),
            }
            assert_eq!(table.id(), table_id);
            assert!(Arc::ptr_eq(
                registry.tables().get(&table_id).unwrap(),
                &table
            ));
            drop((displaced, accepted, stale));
        }
    }

    #[test]
    fn ordered_slots_preserve_terminal_coordinates_and_multiobject_lower_versions() {
        use dreamvm_term::ResidentEtsHashSlotStep as Step;
        for copies in [1, 2] {
            let vm = VmIdentityDomain::new();
            let owner = vm.mint_pid(1, 0).unwrap();
            let registry = ResidentEtsRegistry::new(vm);
            let table = create_table(
                &registry,
                atom("slot_rank_lower_source"),
                owner,
                ResidentEtsCreateOptions {
                    table_type: TableType::OrderedSet,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                matches!(table.begin_slot(0), Ok(None)),
                "empty terminal remains exact"
            );
            let ordered = table.ordered().unwrap();
            let objects = (0..copies)
                .map(|index| OwnedTerm::portable_small(10 + index as i64).unwrap())
                .collect();
            let mutation = ordered
                .snapshot()
                .query()
                .prepare_put(OwnedTerm::portable_small(1).unwrap(), objects)
                .unwrap_or_else(|_| panic!("nonempty lower object vector prepares"));
            ordered
                .commit(mutation)
                .unwrap_or_else(|_| panic!("lower version publishes"));
            assert_eq!(ordered.snapshot().key_count(), 1);
            assert_eq!(ordered.snapshot().object_count(), copies);
            for slot in 0..copies {
                let mut cursor = table.begin_slot(slot).unwrap().unwrap();
                #[cfg(feature = "ordered-slot-rank")]
                assert_eq!(
                    matches!(&cursor, ResidentEtsSlotCursor::OrderedRank(_)),
                    copies == 1
                );
                assert!(matches!(cursor.advance(0), Ok(Step::Pending { work: 0 })));
                let mut object = None;
                for _ in 0..4 {
                    match cursor
                        .advance(1)
                        .unwrap_or_else(|_| panic!("unchanged lower slot advances"))
                    {
                        Step::Pending { work: 1 } => {}
                        Step::Object {
                            object: found,
                            work: 1,
                        } => {
                            object = Some(found);
                            break;
                        }
                        _ => panic!("exact lower slot object"),
                    }
                }
                assert_eq!(object.unwrap().as_portable_small(), Some(10 + slot as i64));
                assert!(matches!(cursor.advance(0), Ok(Step::End { work: 0 })));
            }
            assert!(matches!(table.begin_slot(copies), Ok(None)));
            assert!(matches!(
                table.begin_slot(copies + 1),
                Err(ResidentEtsRawKeyRejection::Projection)
            ));
        }
    }

    #[test]
    fn ordered_table_type_selects_the_arithmetic_route_owner() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("selected_ordered"),
            owner,
            ResidentEtsCreateOptions {
                table_type: TableType::OrderedSet,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        assert!(table.hash().is_none());
        assert_eq!(table.ordered().unwrap().snapshot().key_count(), 0);
    }

    #[test]
    fn create_refusals_return_the_exact_unpublished_owner() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let foreign_owner = VmIdentityDomain::new().mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);

        let foreign = ResidentEtsCreateRequest::new(
            atom("foreign_owner"),
            foreign_owner.clone(),
            ResidentEtsCreateOptions::default(),
        );
        let failure = registry
            .prepare_create(foreign)
            .err()
            .expect("a foreign owner must be rejected before publication");
        let (request, reason) = failure.into_parts();
        let (name, recovered_owner, options) = request.into_parts();
        assert_eq!(reason, ResidentEtsCreateFailure::ForeignVm);
        assert_eq!(name, atom("foreign_owner"));
        assert_eq!(recovered_owner, foreign_owner);
        assert_eq!(options.table_type, TableType::Set);
        assert_eq!(registry.table_count(), 0);

        let first = match registry.prepare_create(ResidentEtsCreateRequest::new(
            atom("duplicate_name"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                ..ResidentEtsCreateOptions::default()
            },
        )) {
            Ok(prepared) => prepared,
            Err(_) => panic!("the first named draft must prepare"),
        };
        let second = match registry.prepare_create(ResidentEtsCreateRequest::new(
            atom("duplicate_name"),
            owner,
            ResidentEtsCreateOptions {
                named_table: true,
                ..ResidentEtsCreateOptions::default()
            },
        )) {
            Ok(prepared) => prepared,
            Err(_) => panic!("the competing named draft must prepare before publication"),
        };
        assert!(registry.commit_create(first).is_ok());
        let failure = registry
            .commit_create(second)
            .err()
            .expect("the exact unpublished duplicate must be returned");
        let (prepared, reason) = failure.into_parts();
        assert_eq!(reason, ResidentEtsCreateFailure::NameExists);
        assert!(matches!(
            prepared.public_handle(),
            ResidentEtsPublicHandle::Named(name) if name == atom("duplicate_name")
        ));
        assert_eq!(registry.table_count(), 1);
    }

    #[test]
    fn create_system_limit_and_stale_delete_preserve_exact_receipts() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        *registry
            .next_id
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = MAX_TID_SEQUENCE + 1;
        let request = ResidentEtsCreateRequest::new(
            atom("exhausted"),
            owner.clone(),
            ResidentEtsCreateOptions::default(),
        );
        let failure = registry
            .prepare_create(request)
            .err()
            .expect("an exhausted tid sequence must reject without publication");
        let (request, reason) = failure.into_parts();
        assert_eq!(reason, ResidentEtsCreateFailure::SystemLimit);
        let (name, recovered_owner, _) = request.into_parts();
        assert_eq!(name, atom("exhausted"));
        assert_eq!(recovered_owner, owner);
        assert_eq!(registry.table_count(), 0);

        *registry
            .next_id
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 1;
        let table = create_table(
            &registry,
            atom("delete_receipt"),
            owner,
            ResidentEtsCreateOptions::default(),
        )
        .unwrap();
        let first = match registry.prepare_delete(Arc::clone(&table)) {
            Ok(receipt) => receipt,
            Err(_) => panic!("the live table must yield its first delete receipt"),
        };
        let stale = match registry.prepare_delete(Arc::clone(&table)) {
            Ok(receipt) => receipt,
            Err(_) => panic!("the live table must yield a competing delete receipt"),
        };
        assert!(registry.commit_delete(first).is_ok());
        let failure = registry
            .commit_delete(stale)
            .err()
            .expect("a consumed table publication must reject the stale receipt");
        let (receipt, reason) = failure.into_parts();
        assert!(Arc::ptr_eq(receipt.table(), &table));
        assert!(matches!(reason, ResidentEtsTableLookup::Missing));
    }

    #[test]
    fn heir_data_moves_only_with_the_unpublished_table_owner() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let data = OwnedTerm::portable_small(37).unwrap();
        let prepared = match registry.prepare_create(ResidentEtsCreateRequest::new(
            atom("heir_data"),
            owner,
            ResidentEtsCreateOptions {
                heir: Some((heir.clone(), Some(data))),
                ..ResidentEtsCreateOptions::default()
            },
        )) {
            Ok(prepared) => prepared,
            Err(_) => panic!("a local heir draft must prepare"),
        };
        assert_eq!(registry.table_count(), 0);
        let table = match registry.commit_create(prepared) {
            Ok(table) => table,
            Err(_) => panic!("the local heir draft must publish"),
        };
        let (stored_heir, stored_data) = table.heir().expect("heir metadata remains owned");
        assert_eq!(stored_heir, heir);
        assert!(stored_data.is_some());
    }

    #[test]
    fn all_snapshot_freezes_named_and_anonymous_handles_in_creation_order() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let anonymous = create_table(
            &registry,
            atom("anonymous_metadata"),
            owner.clone(),
            ResidentEtsCreateOptions::default(),
        )
        .unwrap();
        let named = create_table(
            &registry,
            atom("named_handle"),
            owner,
            ResidentEtsCreateOptions {
                named_table: true,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let frozen = registry.snapshot_all().unwrap();
        let mut exit_scan = registry.begin_fixation_exit(anonymous.owner()).unwrap();
        let admitted_ids = [anonymous.id(), named.id()];
        assert_eq!(&*exit_scan.snapshot, &admitted_ids);
        assert_eq!(frozen.generation(), 2);
        assert_eq!(frozen.len(), 2);
        assert!(matches!(
            frozen.handle(0),
            Some(ResidentEtsPublicHandle::Anonymous(tid)) if tid.table() == anonymous.id()
        ));
        assert!(matches!(
            frozen.handle(1),
            Some(ResidentEtsPublicHandle::Named(name)) if *name == named.name()
        ));

        remove_table(&registry, named).unwrap();
        assert_eq!(registry.snapshot_all().unwrap().generation(), 3);
        assert_eq!(
            frozen.len(),
            2,
            "a frozen all/0 cohort is not replayed after directory mutation"
        );
        let replacement = create_table(
            &registry,
            atom("named_handle"),
            anonymous.owner(),
            ResidentEtsCreateOptions {
                named_table: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            !exit_scan.snapshot.contains(&replacement.id()),
            "a reused public name cannot replace an admitted internal identity"
        );
        assert_eq!(&*exit_scan.snapshot, &admitted_ids);
        assert!(matches!(
            registry.advance_fixation_exit(&mut exit_scan, 64),
            Ok(ResidentEtsFixationExitStep::Complete)
        ));
        assert_eq!(exit_scan.next, admitted_ids.len());
        exit_scan.retire().unwrap();
    }

    #[test]
    fn info_snapshot_preserves_exact_metadata_and_scalar_shapes() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("info_metadata"),
            owner.clone(),
            ResidentEtsCreateOptions {
                table_type: TableType::Bag,
                access: AccessMode::Public,
                named_table: true,
                keypos: 2,
                read_concurrency: true,
                write_concurrency: WriteConcurrency::Auto,
                compressed: true,
                decentralized_counters: true,
                heir: Some((heir.clone(), None)),
            },
        )
        .unwrap();

        assert!(matches!(
            table.snapshot_info(ResidentEtsInfoItem::Name).value,
            Some(ResidentEtsInfoValue::Atom(name)) if name == atom("info_metadata")
        ));
        assert!(matches!(
            table.snapshot_info(ResidentEtsInfoItem::Owner).value,
            Some(ResidentEtsInfoValue::Pid(observed)) if observed == owner
        ));
        assert!(matches!(
            table.snapshot_info(ResidentEtsInfoItem::Heir).value,
            Some(ResidentEtsInfoValue::Pid(observed)) if observed == heir
        ));
        assert!(matches!(
            table.snapshot_info(ResidentEtsInfoItem::Id).value,
            Some(ResidentEtsInfoValue::Tid(tid)) if tid.table() == table.id()
        ));
        assert!(matches!(
            table.snapshot_info(ResidentEtsInfoItem::Size).value,
            Some(ResidentEtsInfoValue::Unsigned(0))
        ));
        assert!(matches!(
            table.snapshot_info(ResidentEtsInfoItem::Fixed).value,
            Some(ResidentEtsInfoValue::Boolean(false))
        ));
        assert!(matches!(
            table
                .snapshot_info(ResidentEtsInfoItem::WriteConcurrency)
                .value,
            Some(ResidentEtsInfoValue::WriteConcurrency(
                WriteConcurrency::Auto
            ))
        ));
        assert_eq!(
            ResidentEtsInfoItem::from_name("safe_fixed_monotonic_time"),
            Some(ResidentEtsInfoItem::SafeFixedMonotonicTime)
        );
        assert_eq!(ResidentEtsInfoItem::from_name("no_such_item"), None);
    }

    #[test]
    fn binary_info_does_not_drain_deleted_fixed_anchors_in_one_step() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("ac_tab"),
            owner.clone(),
            ResidentEtsCreateOptions {
                named_table: true,
                ..Default::default()
            },
        )
        .unwrap();
        let hash = table.hash().unwrap();
        for key in 0..32 {
            let mutation = hash
                .snapshot()
                .query(key as u64)
                .unwrap()
                .prepare_missing_insert(
                    OwnedTerm::portable_small(key).unwrap(),
                    vec![OwnedTerm::portable_small(key).unwrap()],
                    0,
                )
                .unwrap_or_else(|_| panic!("original table insertion prepares"));
            hash.commit(mutation)
                .unwrap_or_else(|_| panic!("original table insertion publishes"));
        }
        let time = ResidentEtsFixationTime {
            monotonic: 7,
            timestamp: [0; 3],
        };
        let mut fixation = registry.prepare_fixation(Arc::clone(&table), owner, false, true, time);
        let mut ready = false;
        for _ in 0..64 {
            if registry.advance_fixation(&mut fixation, 1).unwrap() {
                ready = true;
                break;
            }
        }
        assert!(ready, "original fixation admission completes");
        drop(registry.commit_fixation(&mut fixation, time).unwrap());
        fixation.retire().unwrap();
        for key in 0..32 {
            let mutation = hash
                .snapshot()
                .query(key)
                .unwrap()
                .select(0)
                .unwrap()
                .prepare_remove()
                .unwrap_or_else(|_| panic!("fixed deletion prepares"));
            hash.commit(mutation)
                .unwrap_or_else(|_| panic!("fixed deletion publishes"));
        }
        assert_eq!(hash.snapshot().object_count(), 0);
        assert_eq!(hash.snapshot().statistics().kept_items, 32);
        let mut cursor = table.begin_binary_info().unwrap();
        assert!(
            matches!(
                cursor.advance().unwrap(),
                ResidentEtsBinaryInfoProgress::Pending {
                    work_charged: 0,
                    scan_work: 1
                }
            ),
            "an empty logical table still has physical anchors to visit in later slices"
        );
        let mut scan_work = 1;
        loop {
            match cursor.advance().unwrap() {
                ResidentEtsBinaryInfoProgress::Pending {
                    work_charged: 0,
                    scan_work: 1,
                } => scan_work += 1,
                ResidentEtsBinaryInfoProgress::End { scan_work: 1 } => {
                    scan_work += 1;
                    break;
                }
                _ => panic!("deleted anchors have physical work and no semantic events"),
            }
        }
        assert_eq!(scan_work, 33, "all anchors and final End are charged");
        let mut missing = registry
            .begin_ac_tab_host_query(
                &table.owner(),
                ResidentAcTabHostKey::Environment {
                    application: atom("sparse_scan_app"),
                    key: atom("missing"),
                },
            )
            .unwrap()
            .unwrap();
        let mut masters = registry
            .begin_ac_tab_application_masters(&table.owner())
            .unwrap()
            .unwrap();
        for _ in 0..32 {
            assert!(matches!(
                missing.advance().unwrap(),
                ResidentAcTabHostQueryStep::Pending
            ));
            assert!(matches!(
                masters.advance().unwrap(),
                ResidentAcTabApplicationMastersStep::Pending
            ));
        }
        assert!(matches!(
            missing.advance().unwrap(),
            ResidentAcTabHostQueryStep::Missing
        ));
        assert!(matches!(
            masters.advance().unwrap(),
            ResidentAcTabApplicationMastersStep::End
        ));
    }

    #[test]
    fn endpoint_lookup_retains_key_and_objects_across_table_clear() {
        use dreamvm_term::{
            PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
            TermBuildRootMap, VmIdentityRuntimeOwner,
        };

        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let key = builder.small(7)?;
            let value = builder.small(71)?;
            let row = builder.tuple(&[key, value])?;
            builder.select_result(row)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_atom: Atom| -> Result<dreamvm_term::AtomIndex, ()> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let row = heap
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let object = heap
            .detach_term(&lease, row.exported_root)
            .unwrap()
            .into_owned()
            .unwrap();
        for table_type in [TableType::Set, TableType::OrderedSet] {
            for reverse in [false, true] {
                let registry = ResidentEtsRegistry::new(vm.clone());
                let table = create_table(
                    &registry,
                    atom("endpoint_snapshot"),
                    vm.mint_pid(1, 0).unwrap(),
                    ResidentEtsCreateOptions {
                        table_type,
                        ..ResidentEtsCreateOptions::default()
                    },
                )
                .unwrap();
                let key = OwnedTerm::portable_small(7).unwrap();
                if let Some(hash) = table.hash() {
                    let mutation = hash
                        .snapshot()
                        .query(7)
                        .unwrap()
                        .prepare_missing_insert(key, vec![object.clone()], 0)
                        .unwrap_or_else(|_| panic!("empty hash table admits the original row"));
                    hash.commit(mutation)
                        .unwrap_or_else(|_| panic!("original row publishes"));
                } else {
                    let ordered = table.ordered().unwrap();
                    let mutation = ordered
                        .snapshot()
                        .query()
                        .prepare_put(key, vec![object.clone()])
                        .unwrap_or_else(|_| panic!("empty ordered table admits the original row"));
                    ordered
                        .commit(mutation)
                        .unwrap_or_else(|_| panic!("original row publishes"));
                }
                let mut frozen = table.begin_raw_keys(reverse).unwrap();
                let (key, live) = frozen.next_with_liveness().unwrap().unwrap();
                assert!(live);
                assert_eq!(key.as_portable_small(), Some(7));
                let mut clear = registry
                    .prepare_clear(Arc::clone(&table))
                    .unwrap_or_else(|_| panic!("current table admits clear"));
                let displaced = registry.commit_clear(&mut clear).unwrap();
                assert!(
                    table
                        .begin_raw_keys(reverse)
                        .unwrap()
                        .next_with_liveness()
                        .unwrap()
                        .is_none()
                );

                let (selected, mut objects) = frozen.selected_lookup().unwrap();
                assert_eq!(selected.as_portable_small(), Some(7));
                assert_eq!(objects.len(), 1);
                let original = objects.next().unwrap().unwrap();
                let values = original
                    .select_same_backing_roles(Box::new([
                        OwnedTermRolePath::root().tuple_field(0).unwrap(),
                        OwnedTermRolePath::root().tuple_field(1).unwrap(),
                    ]))
                    .unwrap()
                    .into_roles();
                assert_eq!(
                    values
                        .iter()
                        .map(OwnedTerm::as_portable_small)
                        .collect::<Vec<_>>(),
                    [Some(7), Some(71)]
                );
                assert!(objects.next().unwrap().is_none());
                drop((displaced, clear, frozen));
            }
        }
    }

    #[test]
    fn binary_info_cursor_is_version_bound_and_work_bounded() {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("binary_cursor"),
            owner,
            ResidentEtsCreateOptions::default(),
        )
        .unwrap();

        let mut empty = table.begin_binary_info().unwrap();
        assert_eq!(
            empty.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::End { scan_work: 1 }
        );

        let key = OwnedTerm::portable_small(7).unwrap();
        let object = OwnedTerm::portable_small(71).unwrap();
        let route = table.hash().unwrap().snapshot().query(0x71).unwrap();
        let mutation = route
            .prepare_missing_insert(key, vec![object], 0)
            .unwrap_or_else(|_| panic!("one absent small key must prepare"));
        table
            .hash()
            .unwrap()
            .commit(mutation)
            .unwrap_or_else(|_| panic!("one absent small key must publish"));

        let mut frozen = table.begin_binary_info().unwrap();
        assert_eq!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 1
            }
        );
        assert_eq!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 1
            }
        );
        assert!(matches!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 0
            }
        ));
        let next = table.hash().unwrap().snapshot().query(0x72).unwrap();
        let mutation = next
            .prepare_missing_insert(
                OwnedTerm::portable_small(8).unwrap(),
                vec![OwnedTerm::portable_small(81).unwrap()],
                0,
            )
            .unwrap_or_else(|_| panic!("the second absent small key must prepare"));
        table
            .hash()
            .unwrap()
            .commit(mutation)
            .unwrap_or_else(|_| panic!("the second absent small key must publish"));
        assert!(matches!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 1,
                scan_work: 0
            }
        ));
        assert_eq!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 1
            }
        );
        assert_eq!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::End { scan_work: 1 },
            "a frozen cursor never admits an object from a newer publication"
        );
        assert_eq!(
            frozen.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::End { scan_work: 1 },
            "a completed cursor never recaptures a newer table publication"
        );

        let selected = table
            .hash()
            .unwrap()
            .snapshot()
            .query(0x71)
            .unwrap()
            .select(0)
            .unwrap();
        let mut keyed = ResidentEtsBinaryInfoCursor::from_hash_key(selected.objects().unwrap());
        assert!(matches!(
            keyed.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 0
            }
        ));
        assert!(matches!(
            keyed.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 1,
                scan_work: 0
            }
        ));
        assert_eq!(
            keyed.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::End { scan_work: 0 },
            "a keyed cursor does not enter a second table key"
        );
    }
}
