//! Compact publication and route authority for the RA-7 shadow experiment.
//!
//! The state snapshot reports protocol events. The separate memory snapshot
//! reports shared capacity and live holder ownership, but does not claim
//! operation costs, reference-count traffic, allocator-private overhead, or
//! the lifetime of text references held outside the table.

use core::fmt;
use std::num::{NonZeroU32, NonZeroU64};

use thiserror::Error;

use super::{
    Arc, BindingPublicationError, BindingQuiescence, BindingState, BindingTableId,
    ModuleGeneration, ModuleId, Mutex, SoftPurgeOutcome, TextArtifactRef, TextBindingLease,
    VmLifecycle, lock,
};

mod accounting;
mod holders;

pub use accounting::{
    CompactAuthorityMemoryLayout, CompactAuthorityMemorySnapshot,
    CompactAuthorityMemoryUnavailable, CompactRetainedAuthorityMemorySnapshot,
    CompactSharedMemorySnapshot,
};
use accounting::{CompactMemoryLedger, initial_shared_bytes, segment_capacity_bytes};

pub use holders::{
    Compact16ActiveLease, Compact16ExactGenerationLease, Compact16ExitLease,
    Compact16StatepointLease, Compact16SuspendedLease, CompactActiveLease,
    CompactExactGenerationLease, CompactExitLease, CompactHolderLedger, CompactStatepointLease,
    CompactSuspendedLease, Heap8ActiveLease, Heap8ExactGenerationLease, Heap8ExitLease,
    Heap8StatepointLease, Heap8SuspendedLease, Wide24ActiveLease, Wide24ExactGenerationLease,
    Wide24ExitLease, Wide24StatepointLease, Wide24SuspendedLease,
};
use holders::{CompactHolderCounts, HolderPhase};

const MAX_COMPACT_PUBLICATION_SEGMENTS: u32 = 4_096;
const MAX_COMPACT_PUBLICATION_SLOTS_PER_SEGMENT: u32 = 4_096;
const MAX_COMPACT_PUBLICATION_SLOTS: u64 = 1_048_576;
const MAX_COMPACT_PUBLICATION_ROUTES: u32 = 65_536;

mod sealed {
    pub trait Sealed {}
}

/// Internal key policy for the feature-gated compact publication experiment.
///
/// The trait is public only because the shadow table exposes policy-specific
/// type aliases. Its sealing prevents callers from inventing key encodings.
#[doc(hidden)]
pub trait CompactTokenPolicy: sealed::Sealed + fmt::Debug + Send + Sync + 'static {
    #[doc(hidden)]
    type Generation: Copy + fmt::Debug + Eq + Send + Sync;
    #[doc(hidden)]
    type Key: Copy + fmt::Debug + Eq + Send + Sync;

    #[doc(hidden)]
    const NAME: &'static str;
    #[doc(hidden)]
    const MAX_SLOT: u64;
    #[doc(hidden)]
    const HEAP_BACKED_STOPPED_OWNER: bool;

    #[doc(hidden)]
    fn generation(seed: u64) -> Option<Self::Generation>;
    #[doc(hidden)]
    fn generation_value(generation: Self::Generation) -> u64;
    #[doc(hidden)]
    fn next_generation(generation: Self::Generation) -> Option<Self::Generation>;
    #[doc(hidden)]
    fn key(slot: u64, generation: Self::Generation) -> Option<Self::Key>;
    #[doc(hidden)]
    fn slot(key: Self::Key) -> u64;
    #[doc(hidden)]
    fn key_generation(key: Self::Key) -> Self::Generation;
}

/// Eight-byte stopped-owner challenger with its exact owner in a heap cell.
///
/// This policy is an unselected tournament representation. The outer stopped
/// token is pointer-sized, but that shape excludes its unique heap allocation
/// and retained table `Arc`.
#[derive(Debug)]
pub struct Heap8TokenPolicy;

/// Packed route key with a 32-bit slot and generation.
#[derive(Debug)]
pub struct Compact16TokenPolicy;

/// Full-width route key control with 64-bit slot and generation fields.
#[derive(Debug)]
pub struct Wide24TokenPolicy;

impl sealed::Sealed for Heap8TokenPolicy {}
impl sealed::Sealed for Compact16TokenPolicy {}
impl sealed::Sealed for Wide24TokenPolicy {}

fn packed_generation(seed: u64) -> Option<NonZeroU32> {
    u32::try_from(seed).ok().and_then(NonZeroU32::new)
}

fn packed_key(slot: u64, generation: NonZeroU32) -> Option<NonZeroU64> {
    let slot = u32::try_from(slot).ok()?;
    NonZeroU64::new((u64::from(generation.get()) << 32) | u64::from(slot))
}

macro_rules! impl_packed_policy {
    ($policy:ty, $name:literal, $heap_backed_stopped_owner:literal) => {
        impl CompactTokenPolicy for $policy {
            type Generation = NonZeroU32;
            type Key = NonZeroU64;

            const NAME: &'static str = $name;
            const MAX_SLOT: u64 = u32::MAX as u64;
            const HEAP_BACKED_STOPPED_OWNER: bool = $heap_backed_stopped_owner;

            fn generation(seed: u64) -> Option<Self::Generation> {
                packed_generation(seed)
            }

            fn generation_value(generation: Self::Generation) -> u64 {
                u64::from(generation.get())
            }

            fn next_generation(generation: Self::Generation) -> Option<Self::Generation> {
                generation.get().checked_add(1).and_then(NonZeroU32::new)
            }

            fn key(slot: u64, generation: Self::Generation) -> Option<Self::Key> {
                packed_key(slot, generation)
            }

            fn slot(key: Self::Key) -> u64 {
                key.get() & u64::from(u32::MAX)
            }

            fn key_generation(key: Self::Key) -> Self::Generation {
                NonZeroU32::new((key.get() >> 32) as u32)
                    .expect("packed token generations are nonzero")
            }
        }
    };
}

impl_packed_policy!(Heap8TokenPolicy, "heap8_stopped_owner", true);
impl_packed_policy!(Compact16TokenPolicy, "compact16_route_key", false);

/// Full-width key used only by the twenty-four-byte correctness control.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WideTokenKey {
    slot: u64,
    generation: NonZeroU64,
}

impl CompactTokenPolicy for Wide24TokenPolicy {
    type Generation = NonZeroU64;
    type Key = WideTokenKey;

    const NAME: &'static str = "wide24_route_key";
    const MAX_SLOT: u64 = u64::MAX;
    const HEAP_BACKED_STOPPED_OWNER: bool = false;

    fn generation(seed: u64) -> Option<Self::Generation> {
        NonZeroU64::new(seed)
    }

    fn generation_value(generation: Self::Generation) -> u64 {
        generation.get()
    }

    fn next_generation(generation: Self::Generation) -> Option<Self::Generation> {
        generation.get().checked_add(1).and_then(NonZeroU64::new)
    }

    fn key(slot: u64, generation: Self::Generation) -> Option<Self::Key> {
        Some(WideTokenKey { slot, generation })
    }

    fn slot(key: Self::Key) -> u64 {
        key.slot
    }

    fn key_generation(key: Self::Key) -> Self::Generation {
        key.generation
    }
}

/// Hard bounds for one compact-token table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactTableLimits {
    pub max_segments: u32,
    pub slots_per_segment: u32,
    pub max_free_slots: u32,
    pub max_routes: u32,
}

impl Default for CompactTableLimits {
    fn default() -> Self {
        Self {
            max_segments: 64,
            slots_per_segment: 256,
            max_free_slots: 4_096,
            max_routes: 4_096,
        }
    }
}

/// Typed failure from the compact-token shadow.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CompactTokenError {
    #[error("compact publication table limits are invalid")]
    InvalidLimits,
    #[error("compact publication table reached its bounded slot capacity")]
    SlotCapacity,
    #[error("compact publication table reached its bounded route capacity")]
    RouteCapacity,
    #[error("compact publication table could not reserve bounded storage")]
    AllocationFailed,
    #[error("publication token belongs to another compact publication table allocation")]
    ForeignPublicationToken,
    #[error("publication token no longer names the exact module route epoch")]
    StalePublicationToken,
    #[error("binding belongs to another compact publication table allocation")]
    ForeignBinding,
    #[error("binding slot or generation is stale")]
    StaleGeneration,
    #[error("current binding is unavailable")]
    BindingUnavailable,
    #[error("binding is not in a legal state for this transition")]
    IllegalTransition,
    #[error("stopped authority belongs to another compact table allocation")]
    ForeignToken,
    #[error("VM binding table is closing")]
    VmClosing,
    #[error("module already retains an old generation")]
    OldGenerationOccupied,
    #[error("module generation is already current or old")]
    DuplicateModuleGeneration,
    #[error("slot generation is exhausted and was tombstoned")]
    GenerationExhausted,
    #[error("module route epoch is exhausted")]
    RouteEpochExhausted,
    #[error("lifetime counter overflow")]
    CounterOverflow,
    #[error("immutable text is unavailable or retiring")]
    TextUnavailable,
}

impl From<BindingPublicationError> for CompactTokenError {
    fn from(error: BindingPublicationError) -> Self {
        match error {
            BindingPublicationError::TextUnavailable => Self::TextUnavailable,
            BindingPublicationError::CounterOverflow => Self::CounterOverflow,
            _ => Self::TextUnavailable,
        }
    }
}

/// State-event ledger for one compact publication table.
///
/// This is deliberately not an operation-cost or full-reference-lifetime
/// report. It does not count locks, scans, allocations, `Arc` operations,
/// `TextArtifactRef` internal synchronization, or ordinary reference drops.
/// The snapshot equations classify publication-token decisions, publication
/// outcomes, and logical binding residency only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactStateLedger {
    /// True when any retained ledger field overflowed and saturated at `u64::MAX`.
    pub saturated: bool,
    /// Calls to `prepare_publication`.
    pub publication_token_prepare_attempts: u64,
    /// `prepare_publication` calls returning `Err`.
    pub publication_token_prepare_rejections: u64,
    /// `prepare_publication` calls returning a token.
    pub publication_tokens_prepared: u64,
    /// Owned prepared tokens consumed by `abandon_publication`.
    pub publication_tokens_explicitly_abandoned: u64,
    /// Owned prepared tokens consumed by `publish_current`, regardless of outcome.
    pub owned_publication_tokens_consumed: u64,
    /// Calls to `publish_current`, including calls with a foreign token.
    pub publication_attempts: u64,
    /// `publish_current` calls returning `Err`.
    pub publication_rejections: u64,
    /// Publication rejections caused by an obsolete route snapshot.
    pub stale_publication_rejections: u64,
    /// Publication calls rejected because the token belongs to another table.
    pub foreign_publication_rejections: u64,
    /// Successful publications. Each creates one logically resident binding.
    pub publications: u64,
    /// Successful publications that move a prior current binding to old.
    pub reloads: u64,
    /// Old bindings moved into the soft-purge checking state.
    pub soft_purge_checks: u64,
    /// Soft-purge checks restored to old because holder authority remained.
    pub soft_purge_aborts: u64,
    /// Soft-purge checks consumed when close logically reclaims their entries.
    pub soft_purge_close_supersessions: u64,
    /// Soft-purge checks committed to logical reclamation.
    pub soft_purge_commits: u64,
    /// Old bindings committed directly to logical reclamation.
    pub hard_purge_commits: u64,
    /// Current bindings explicitly unloaded and logically reclaimed.
    pub current_unloads: u64,
    /// Entries removed from table slots after their final holder is released.
    pub logical_binding_reclaims: u64,
    /// Reclaimed slots whose generation could not advance and were tombstoned.
    pub generation_tombstones: u64,
    /// Prepare calls rejected because the snapshot cannot cover mandatory route clears.
    pub prepare_route_headroom_rejections: u64,
    /// Final publication validations rejected for route-epoch exhaustion.
    pub publication_route_headroom_rejections: u64,
    /// Routes tombstoned after their last mandatory clear consumed terminal epoch.
    pub route_tombstones: u64,
    /// First transitions from open to closing.
    pub close_begins: u64,
    /// Resident entries committed to retirement by the first close transition.
    ///
    /// The historical field name is retained so the publication-only A1
    /// packet remains comparable. With holders, reclamation can occur later.
    pub close_logical_reclaims: u64,
    /// Closing tables that reached zero logically resident bindings.
    pub close_completions: u64,
    /// Maximum simultaneous logically resident bindings.
    pub peak_occupied_bindings: u64,
}

macro_rules! compact_ledger_add {
    ($ledger:expr, $field:ident, $amount:expr) => {{
        let ledger = &mut $ledger;
        let amount: u64 = $amount;
        if let Some(next) = ledger.$field.checked_add(amount) {
            ledger.$field = next;
        } else {
            ledger.$field = u64::MAX;
            ledger.saturated = true;
        }
    }};
}

macro_rules! compact_ledger_inc {
    ($ledger:expr, $field:ident) => {
        compact_ledger_add!($ledger, $field, 1_u64)
    };
}

fn checked_accumulate(total: &mut u64, amount: u64, saturated: &mut bool) {
    if let Some(next) = total.checked_add(amount) {
        *total = next;
    } else {
        *total = u64::MAX;
        *saturated = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactRouteEpoch {
    Live(NonZeroU64),
    Exhausted,
}

/// Diagnostic state of one stable module route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactRouteEpochState {
    Live(NonZeroU64),
    Tombstoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactPublicationRouteSnapshot {
    Absent,
    Present { route_index: u32, epoch: NonZeroU64 },
}

struct CompactEntry {
    module: ModuleId,
    route_index: u32,
    module_generation: ModuleGeneration,
    binding_generation: NonZeroU64,
    state: BindingState,
    text: TextArtifactRef,
    _text_binding_lease: TextBindingLease,
    holders: CompactHolderCounts,
}

enum CompactSlotState {
    Vacant,
    Occupied(CompactEntry),
    Tombstoned,
}

pub(super) struct CompactSlot<P: CompactTokenPolicy> {
    generation: P::Generation,
    state: CompactSlotState,
}

pub(super) struct CompactRoute<P: CompactTokenPolicy> {
    module: ModuleId,
    epoch: CompactRouteEpoch,
    current: Option<P::Key>,
    old: Option<P::Key>,
}

pub(super) struct CompactTableInner<P: CompactTokenPolicy> {
    id: BindingTableId,
    lifecycle: VmLifecycle,
    limits: CompactTableLimits,
    generation_seed: P::Generation,
    route_epoch_seed: NonZeroU64,
    next_binding_generation: u64,
    segments: Vec<Vec<CompactSlot<P>>>,
    free_slots: Vec<u64>,
    routes: Vec<CompactRoute<P>>,
    occupied_count: u64,
    live_holder_count: u64,
    fault_next_holder_overflow: Option<HolderPhase>,
    fault_next_publication_generation_exhausted: bool,
    ledger: CompactStateLedger,
    holder_ledger: CompactHolderLedger,
    memory_ledger: CompactMemoryLedger,
}

pub(super) struct CompactTableShared<P: CompactTokenPolicy> {
    inner: Mutex<CompactTableInner<P>>,
}

/// One bounded segmented table and state machine shared by all token policies.
pub struct CompactCodeBindingTable<P: CompactTokenPolicy> {
    shared: Arc<CompactTableShared<P>>,
}

impl<P: CompactTokenPolicy> Clone for CompactCodeBindingTable<P> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<P: CompactTokenPolicy> fmt::Debug for CompactCodeBindingTable<P> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = lock(&self.shared.inner);
        formatter
            .debug_struct("CompactCodeBindingTable")
            .field("policy", &P::NAME)
            .field("id", &inner.id)
            .field("lifecycle", &inner.lifecycle)
            .finish_non_exhaustive()
    }
}

/// Move-only authority to publish one exact module generation.
///
/// Preparing and dropping a token does not create or alter a module route.
/// Call [`CompactCodeBindingTable::abandon_publication`] when explicit
/// abandonment accounting is useful. A plain drop only releases its `Arc`: it
/// takes no table lock and changes no route, entry, or ledger field. Ordinary
/// final-`Arc` destruction can still destroy the allocation and its contents.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::CompactPublicationToken;
///
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<CompactPublicationToken<
///     dreamvm_jit_cranelift::Compact16TokenPolicy,
/// >>();
/// ```
#[must_use = "publish this exact generation or abandon it explicitly"]
pub struct CompactPublicationToken<P: CompactTokenPolicy> {
    table: Arc<CompactTableShared<P>>,
    module: ModuleId,
    module_generation: ModuleGeneration,
    route: CompactPublicationRouteSnapshot,
}

impl<P: CompactTokenPolicy> fmt::Debug for CompactPublicationToken<P> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompactPublicationToken")
            .field("policy", &P::NAME)
            .field("module", &self.module)
            .field("module_generation", &self.module_generation)
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

impl<P: CompactTokenPolicy> CompactPublicationToken<P> {
    pub fn table(&self) -> BindingTableId {
        lock(&self.table.inner).id
    }

    pub const fn module(&self) -> ModuleId {
        self.module
    }

    pub const fn module_generation(&self) -> ModuleGeneration {
        self.module_generation
    }
}

/// Cloneable navigation handle. It is not execution or stopped-process authority.
///
/// The handle retains the shared table allocation even after its entry is
/// logically reclaimed. It does not retain the entry's text reference. A
/// stale handle reports no binding state, but its `table` method remains valid.
pub struct CompactBindingRef<P: CompactTokenPolicy> {
    table: Arc<CompactTableShared<P>>,
    key: P::Key,
}

impl<P: CompactTokenPolicy> Clone for CompactBindingRef<P> {
    fn clone(&self) -> Self {
        Self {
            table: Arc::clone(&self.table),
            key: self.key,
        }
    }
}

impl<P: CompactTokenPolicy> fmt::Debug for CompactBindingRef<P> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompactBindingRef")
            .field("policy", &P::NAME)
            .field("slot", &P::slot(self.key))
            .field(
                "generation",
                &P::generation_value(P::key_generation(self.key)),
            )
            .finish_non_exhaustive()
    }
}

impl<P: CompactTokenPolicy> CompactBindingRef<P> {
    pub fn table(&self) -> BindingTableId {
        lock(&self.table.inner).id
    }

    pub fn slot(&self) -> u64 {
        P::slot(self.key)
    }

    pub fn slot_generation(&self) -> u64 {
        P::generation_value(P::key_generation(self.key))
    }
}

pub type Heap8CodeBindingTable = CompactCodeBindingTable<Heap8TokenPolicy>;
pub type Compact16CodeBindingTable = CompactCodeBindingTable<Compact16TokenPolicy>;
pub type Wide24CodeBindingTable = CompactCodeBindingTable<Wide24TokenPolicy>;
pub type Heap8PublicationToken = CompactPublicationToken<Heap8TokenPolicy>;
pub type Compact16PublicationToken = CompactPublicationToken<Compact16TokenPolicy>;
pub type Wide24PublicationToken = CompactPublicationToken<Wide24TokenPolicy>;
pub type Heap8BindingRef = CompactBindingRef<Heap8TokenPolicy>;
pub type Compact16BindingRef = CompactBindingRef<Compact16TokenPolicy>;
pub type Wide24BindingRef = CompactBindingRef<Wide24TokenPolicy>;

impl<P: CompactTokenPolicy> CompactCodeBindingTable<P> {
    pub fn new(id: BindingTableId, limits: CompactTableLimits) -> Result<Self, CompactTokenError> {
        Self::with_generation_seed(id, limits, 1)
    }

    pub fn with_generation_seed(
        id: BindingTableId,
        limits: CompactTableLimits,
        generation_seed: u64,
    ) -> Result<Self, CompactTokenError> {
        Self::with_generation_seeds(id, limits, generation_seed, 1)
    }

    #[doc(hidden)]
    pub fn with_generation_seeds(
        id: BindingTableId,
        limits: CompactTableLimits,
        generation_seed: u64,
        route_epoch_seed: u64,
    ) -> Result<Self, CompactTokenError> {
        validate_limits::<P>(limits)?;
        let generation_seed =
            P::generation(generation_seed).ok_or(CompactTokenError::InvalidLimits)?;
        let route_epoch_seed =
            NonZeroU64::new(route_epoch_seed).ok_or(CompactTokenError::InvalidLimits)?;
        let segment_capacity =
            usize::try_from(limits.max_segments).map_err(|_| CompactTokenError::InvalidLimits)?;
        let free_slot_capacity =
            usize::try_from(limits.max_free_slots).map_err(|_| CompactTokenError::InvalidLimits)?;
        let route_capacity =
            usize::try_from(limits.max_routes).map_err(|_| CompactTokenError::InvalidLimits)?;
        let mut segments = Vec::new();
        segments
            .try_reserve_exact(segment_capacity)
            .map_err(|_| CompactTokenError::AllocationFailed)?;
        let mut free_slots = Vec::new();
        free_slots
            .try_reserve_exact(free_slot_capacity)
            .map_err(|_| CompactTokenError::AllocationFailed)?;
        let mut routes = Vec::new();
        routes
            .try_reserve_exact(route_capacity)
            .map_err(|_| CompactTokenError::AllocationFailed)?;
        let shared_bytes = initial_shared_bytes::<P>(
            segments.capacity(),
            free_slots.capacity(),
            routes.capacity(),
        )?;
        let memory_ledger = CompactMemoryLedger::with_shared_bytes(shared_bytes)?;
        Ok(Self {
            shared: Arc::new(CompactTableShared {
                inner: Mutex::new(CompactTableInner {
                    id,
                    lifecycle: VmLifecycle::Open,
                    limits,
                    generation_seed,
                    route_epoch_seed,
                    next_binding_generation: 1,
                    segments,
                    free_slots,
                    routes,
                    occupied_count: 0,
                    live_holder_count: 0,
                    fault_next_holder_overflow: None,
                    fault_next_publication_generation_exhausted: false,
                    ledger: CompactStateLedger::default(),
                    holder_ledger: CompactHolderLedger::default(),
                    memory_ledger,
                }),
            }),
        })
    }

    /// Captures one stable publication snapshot after proving route headroom.
    ///
    /// An absent or empty route must be able to publish and later clear its
    /// one current binding. A route with a current binding must be able to
    /// advance for replacement and then clear both old and current bindings.
    /// This check reserves nothing. Final validation runs once before and once
    /// after text-lease acquisition, so a competing token can still make this
    /// token stale.
    pub fn prepare_publication(
        &self,
        module: ModuleId,
        module_generation: ModuleGeneration,
    ) -> Result<CompactPublicationToken<P>, CompactTokenError> {
        let mut table = lock(&self.shared.inner);
        compact_ledger_inc!(table.ledger, publication_token_prepare_attempts);
        let route = match table
            .check_table_gate()
            .and_then(|()| table.prepare_publication_route(module))
        {
            Ok(route) => route,
            Err(error) => {
                compact_ledger_inc!(table.ledger, publication_token_prepare_rejections);
                if error == CompactTokenError::RouteEpochExhausted {
                    compact_ledger_inc!(table.ledger, prepare_route_headroom_rejections);
                }
                return Err(error);
            }
        };
        compact_ledger_inc!(table.ledger, publication_tokens_prepared);
        Ok(CompactPublicationToken {
            table: Arc::clone(&self.shared),
            module,
            module_generation,
            route,
        })
    }

    pub fn abandon_publication(
        &self,
        token: CompactPublicationToken<P>,
    ) -> Result<(), CompactTokenError> {
        let mut table = lock(&self.shared.inner);
        if !Arc::ptr_eq(&self.shared, &token.table) {
            return Err(CompactTokenError::ForeignPublicationToken);
        }
        compact_ledger_inc!(table.ledger, publication_tokens_explicitly_abandoned);
        Ok(())
    }

    pub fn publish_current(
        &self,
        token: CompactPublicationToken<P>,
        text: TextArtifactRef,
    ) -> Result<CompactBindingRef<P>, CompactTokenError> {
        {
            let mut table = lock(&self.shared.inner);
            compact_ledger_inc!(table.ledger, publication_attempts);
            if !Arc::ptr_eq(&self.shared, &token.table) {
                table.record_publication_rejection(CompactTokenError::ForeignPublicationToken);
                return Err(CompactTokenError::ForeignPublicationToken);
            }
            compact_ledger_inc!(table.ledger, owned_publication_tokens_consumed);
            if let Err(error) = table
                .check_table_gate()
                .and_then(|()| table.plan_publication(&token).map(|_| ()))
            {
                table.record_publication_rejection(error.clone());
                return Err(error);
            }
        }
        let text_binding_lease = match text.acquire_binding_lease() {
            Ok(lease) => lease,
            Err(error) => {
                let mut table = lock(&self.shared.inner);
                let error = CompactTokenError::from(error);
                table.record_publication_rejection(error.clone());
                return Err(error);
            }
        };
        let mut table = lock(&self.shared.inner);
        match table.publish_current(&token, text, text_binding_lease) {
            Ok(key) => Ok(CompactBindingRef {
                table: Arc::clone(&self.shared),
                key,
            }),
            Err(error) => {
                table.record_publication_rejection(error.clone());
                Err(error)
            }
        }
    }

    /// Make the next publication exercise terminal binding-generation math.
    #[doc(hidden)]
    pub fn fault_next_publication_generation_exhausted(&self) {
        lock(&self.shared.inner).fault_next_publication_generation_exhausted = true;
    }

    pub fn begin_soft_purge(
        &self,
        binding: &CompactBindingRef<P>,
    ) -> Result<(), CompactTokenError> {
        let key = self.authenticate(binding)?;
        let mut table = lock(&self.shared.inner);
        let entry = table.entry_mut(key)?;
        if entry.state != BindingState::Old {
            return Err(CompactTokenError::IllegalTransition);
        }
        entry.state = BindingState::SoftPurgeChecking;
        compact_ledger_inc!(table.ledger, soft_purge_checks);
        Ok(())
    }

    pub fn finish_soft_purge(
        &self,
        binding: &CompactBindingRef<P>,
    ) -> Result<SoftPurgeOutcome, CompactTokenError> {
        let key = self.authenticate(binding)?;
        let mut table = lock(&self.shared.inner);
        if table.entry(key)?.state != BindingState::SoftPurgeChecking {
            return Err(CompactTokenError::IllegalTransition);
        }
        if !table.entry(key)?.holders.is_empty() {
            table.entry_mut(key)?.state = BindingState::Old;
            compact_ledger_inc!(table.ledger, soft_purge_aborts);
            return Ok(SoftPurgeOutcome::Aborted);
        }
        table.entry_mut(key)?.state = BindingState::Purging;
        compact_ledger_inc!(table.ledger, soft_purge_commits);
        table.reclaim(key)?;
        Ok(SoftPurgeOutcome::Committed)
    }

    pub fn hard_purge(&self, binding: &CompactBindingRef<P>) -> Result<(), CompactTokenError> {
        let key = self.authenticate(binding)?;
        let mut table = lock(&self.shared.inner);
        if table.entry(key)?.state != BindingState::Old {
            return Err(CompactTokenError::IllegalTransition);
        }
        table.entry_mut(key)?.state = BindingState::Purging;
        compact_ledger_inc!(table.ledger, hard_purge_commits);
        if table.entry(key)?.holders.is_empty() {
            table.reclaim(key)?;
        }
        Ok(())
    }

    /// Unloads one current binding from an open table.
    ///
    /// The route remains resident until the binding's final holder releases.
    pub fn unload_current(&self, binding: &CompactBindingRef<P>) -> Result<(), CompactTokenError> {
        let key = self.authenticate(binding)?;
        let mut table = lock(&self.shared.inner);
        if table.entry(key)?.state != BindingState::Current {
            return Err(CompactTokenError::IllegalTransition);
        }
        table.entry_mut(key)?.state = BindingState::Purging;
        compact_ledger_inc!(table.ledger, current_unloads);
        if table.entry(key)?.holders.is_empty() {
            table.reclaim(key)?;
        }
        Ok(())
    }

    pub fn begin_close(&self) {
        let mut table = lock(&self.shared.inner);
        if table.lifecycle != VmLifecycle::Open {
            return;
        }
        table.lifecycle = VmLifecycle::Closing;
        compact_ledger_inc!(table.ledger, close_begins);
        let allocated_slots = table
            .segments
            .len()
            .checked_mul(table.limits.slots_per_segment as usize)
            .expect("validated compact-table geometry fits usize");
        for absolute in 0..allocated_slots {
            let segment = absolute / table.limits.slots_per_segment as usize;
            let offset = absolute % table.limits.slots_per_segment as usize;
            let (reclaim_key, superseded_soft_purge, retirement_committed) = {
                let slot = &mut table.segments[segment][offset];
                let CompactSlotState::Occupied(entry) = &mut slot.state else {
                    continue;
                };
                let superseded_soft_purge = entry.state == BindingState::SoftPurgeChecking;
                let retirement_committed = entry.state != BindingState::Purging;
                if retirement_committed {
                    entry.state = BindingState::Purging;
                }
                (
                    entry.holders.is_empty().then(|| {
                        P::key(
                            u64::try_from(absolute).expect("bounded slot fits u64"),
                            slot.generation,
                        )
                        .expect("validated table geometry produces representable keys")
                    }),
                    superseded_soft_purge,
                    retirement_committed,
                )
            };
            if superseded_soft_purge {
                compact_ledger_inc!(table.ledger, soft_purge_close_supersessions);
            }
            if retirement_committed {
                compact_ledger_inc!(table.ledger, close_logical_reclaims);
            }
            if let Some(reclaim_key) = reclaim_key {
                table
                    .reclaim(reclaim_key)
                    .expect("close reclaim key came from an occupied slot");
            }
        }
        table.finish_close_if_empty();
    }

    pub fn binding_state(&self, binding: &CompactBindingRef<P>) -> Option<BindingState> {
        let key = self.authenticate(binding).ok()?;
        lock(&self.shared.inner)
            .entry(key)
            .ok()
            .map(|entry| entry.state)
    }

    /// Returns the exact route epoch for state-boundary tests and diagnostics.
    pub fn route_epoch_state(&self, module: ModuleId) -> Option<CompactRouteEpochState> {
        let table = lock(&self.shared.inner);
        let route = table.routes.iter().find(|route| route.module == module)?;
        Some(match route.epoch {
            CompactRouteEpoch::Live(epoch) => CompactRouteEpochState::Live(epoch),
            CompactRouteEpoch::Exhausted => CompactRouteEpochState::Tombstoned,
        })
    }

    pub fn snapshot(&self) -> CompactTableSnapshot {
        lock(&self.shared.inner).snapshot()
    }

    fn authenticate(&self, binding: &CompactBindingRef<P>) -> Result<P::Key, CompactTokenError> {
        if !Arc::ptr_eq(&self.shared, &binding.table) {
            return Err(CompactTokenError::ForeignBinding);
        }
        Ok(binding.key)
    }
}

fn validate_limits<P: CompactTokenPolicy>(
    limits: CompactTableLimits,
) -> Result<(), CompactTokenError> {
    if limits.max_segments == 0
        || limits.slots_per_segment == 0
        || limits.max_routes == 0
        || limits.max_segments > MAX_COMPACT_PUBLICATION_SEGMENTS
        || limits.slots_per_segment > MAX_COMPACT_PUBLICATION_SLOTS_PER_SEGMENT
        || limits.max_routes > MAX_COMPACT_PUBLICATION_ROUTES
    {
        return Err(CompactTokenError::InvalidLimits);
    }
    let slots = u64::from(limits.max_segments)
        .checked_mul(u64::from(limits.slots_per_segment))
        .ok_or(CompactTokenError::InvalidLimits)?;
    let max_slot = slots
        .checked_sub(1)
        .ok_or(CompactTokenError::InvalidLimits)?;
    if slots == 0
        || slots > MAX_COMPACT_PUBLICATION_SLOTS
        || max_slot > P::MAX_SLOT
        || u64::from(limits.max_free_slots) > slots
    {
        return Err(CompactTokenError::InvalidLimits);
    }
    Ok(())
}

struct CompactPublicationPlan<P: CompactTokenPolicy> {
    route_index: usize,
    new_route: bool,
    current: Option<P::Key>,
    epoch_after_publication: NonZeroU64,
}

impl<P: CompactTokenPolicy> CompactTableInner<P> {
    fn prepare_publication_route(
        &mut self,
        module: ModuleId,
    ) -> Result<CompactPublicationRouteSnapshot, CompactTokenError> {
        let Some(route_index) = self.find_route_index_for_publication(module) else {
            if self.routes.len() >= self.limits.max_routes as usize {
                return Err(CompactTokenError::RouteCapacity);
            }
            self.next_publication_epoch(None, 1)?;
            return Ok(CompactPublicationRouteSnapshot::Absent);
        };
        let route = &self.routes[route_index];
        let CompactRouteEpoch::Live(epoch) = route.epoch else {
            return Err(CompactTokenError::RouteEpochExhausted);
        };
        let mandatory_clears = if route.current.is_some() { 2 } else { 1 };
        self.next_publication_epoch(Some(epoch), mandatory_clears)?;
        Ok(CompactPublicationRouteSnapshot::Present {
            route_index: u32::try_from(route_index)
                .expect("validated route bound keeps route indexes in u32"),
            epoch,
        })
    }

    fn find_route_index_for_publication(&self, module: ModuleId) -> Option<usize> {
        self.routes.iter().position(|route| route.module == module)
    }

    fn next_publication_epoch(
        &self,
        current: Option<NonZeroU64>,
        references_after_publication: u64,
    ) -> Result<NonZeroU64, CompactTokenError> {
        let next = match current {
            Some(current) => current
                .get()
                .checked_add(1)
                .and_then(NonZeroU64::new)
                .ok_or(CompactTokenError::RouteEpochExhausted)?,
            None => self.route_epoch_seed,
        };
        next.get()
            .checked_add(references_after_publication)
            .ok_or(CompactTokenError::RouteEpochExhausted)?;
        Ok(next)
    }

    fn plan_publication(
        &mut self,
        token: &CompactPublicationToken<P>,
    ) -> Result<CompactPublicationPlan<P>, CompactTokenError> {
        let (route_index, new_route, current, old, current_epoch) = match token.route {
            CompactPublicationRouteSnapshot::Absent => {
                if self
                    .find_route_index_for_publication(token.module)
                    .is_some()
                {
                    return Err(CompactTokenError::StalePublicationToken);
                }
                if self.routes.len() >= self.limits.max_routes as usize {
                    return Err(CompactTokenError::RouteCapacity);
                }
                (self.routes.len(), true, None, None, None)
            }
            CompactPublicationRouteSnapshot::Present { route_index, epoch } => {
                let route_index = route_index as usize;
                let Some(route) = self.routes.get(route_index) else {
                    return Err(CompactTokenError::StalePublicationToken);
                };
                if route.module != token.module || route.epoch != CompactRouteEpoch::Live(epoch) {
                    return Err(CompactTokenError::StalePublicationToken);
                }
                (route_index, false, route.current, route.old, Some(epoch))
            }
        };
        if old.is_some() {
            return Err(CompactTokenError::OldGenerationOccupied);
        }
        for key in [current, old].into_iter().flatten() {
            if self.entry(key)?.module_generation == token.module_generation {
                return Err(CompactTokenError::DuplicateModuleGeneration);
            }
        }
        if let Some(replaced) = current
            && self.entry(replaced)?.state != BindingState::Current
        {
            return Err(CompactTokenError::IllegalTransition);
        }
        let references_after_publication = if current.is_some() { 2 } else { 1 };
        let epoch_after_publication =
            self.next_publication_epoch(current_epoch, references_after_publication)?;
        Ok(CompactPublicationPlan {
            route_index,
            new_route,
            current,
            epoch_after_publication,
        })
    }

    fn record_publication_rejection(&mut self, error: CompactTokenError) {
        compact_ledger_inc!(self.ledger, publication_rejections);
        match error {
            CompactTokenError::ForeignPublicationToken => {
                compact_ledger_inc!(self.ledger, foreign_publication_rejections)
            }
            CompactTokenError::StalePublicationToken => {
                compact_ledger_inc!(self.ledger, stale_publication_rejections)
            }
            CompactTokenError::RouteEpochExhausted => {
                compact_ledger_inc!(self.ledger, publication_route_headroom_rejections)
            }
            _ => {}
        }
    }

    fn publish_current(
        &mut self,
        token: &CompactPublicationToken<P>,
        text: TextArtifactRef,
        text_binding_lease: TextBindingLease,
    ) -> Result<P::Key, CompactTokenError> {
        self.check_table_gate()?;
        let plan = self.plan_publication(token)?;
        let generation_candidate =
            if core::mem::take(&mut self.fault_next_publication_generation_exhausted) {
                u64::MAX
            } else {
                self.next_binding_generation
            };
        let binding_generation =
            NonZeroU64::new(generation_candidate).ok_or(CompactTokenError::GenerationExhausted)?;
        let next_binding_generation = generation_candidate
            .checked_add(1)
            .ok_or(CompactTokenError::GenerationExhausted)?;
        let route_index_u32 = u32::try_from(plan.route_index)
            .expect("validated route bound keeps route indexes in u32");
        let key = self.allocate_slot(CompactEntry {
            module: token.module,
            route_index: route_index_u32,
            module_generation: token.module_generation,
            binding_generation,
            state: BindingState::Current,
            text,
            _text_binding_lease: text_binding_lease,
            holders: CompactHolderCounts::default(),
        })?;

        // Every remaining operation is infallible under the same table lock.
        // A typed allocation failure above therefore leaves routes and the
        // prior current binding exactly unchanged.
        self.next_binding_generation = next_binding_generation;
        if plan.new_route {
            self.routes.push(CompactRoute {
                module: token.module,
                epoch: CompactRouteEpoch::Live(plan.epoch_after_publication),
                current: Some(key),
                old: None,
            });
        } else {
            if let Some(replaced) = plan.current {
                self.entry_mut(replaced)
                    .expect("validated current key remains resident")
                    .state = BindingState::Old;
                self.routes[plan.route_index].old = Some(replaced);
                compact_ledger_inc!(self.ledger, reloads);
            }
            self.routes[plan.route_index].current = Some(key);
            self.routes[plan.route_index].epoch =
                CompactRouteEpoch::Live(plan.epoch_after_publication);
        }
        compact_ledger_inc!(self.ledger, publications);
        Ok(key)
    }

    fn check_table_gate(&mut self) -> Result<(), CompactTokenError> {
        if self.lifecycle != VmLifecycle::Open {
            return Err(CompactTokenError::VmClosing);
        }
        Ok(())
    }

    fn slot(&self, key: P::Key) -> Result<&CompactSlot<P>, CompactTokenError> {
        let absolute = P::slot(key);
        let segment = absolute / u64::from(self.limits.slots_per_segment);
        let offset = absolute % u64::from(self.limits.slots_per_segment);
        let segment = usize::try_from(segment).map_err(|_| CompactTokenError::StaleGeneration)?;
        let offset = usize::try_from(offset).map_err(|_| CompactTokenError::StaleGeneration)?;
        let slot = self
            .segments
            .get(segment)
            .and_then(|segment| segment.get(offset))
            .ok_or(CompactTokenError::StaleGeneration)?;
        if slot.generation != P::key_generation(key) {
            return Err(CompactTokenError::StaleGeneration);
        }
        Ok(slot)
    }

    fn slot_mut(&mut self, key: P::Key) -> Result<&mut CompactSlot<P>, CompactTokenError> {
        let absolute = P::slot(key);
        let segment = absolute / u64::from(self.limits.slots_per_segment);
        let offset = absolute % u64::from(self.limits.slots_per_segment);
        let segment = usize::try_from(segment).map_err(|_| CompactTokenError::StaleGeneration)?;
        let offset = usize::try_from(offset).map_err(|_| CompactTokenError::StaleGeneration)?;
        let slot = self
            .segments
            .get_mut(segment)
            .and_then(|segment| segment.get_mut(offset))
            .ok_or(CompactTokenError::StaleGeneration)?;
        if slot.generation != P::key_generation(key) {
            return Err(CompactTokenError::StaleGeneration);
        }
        Ok(slot)
    }

    fn entry(&self, key: P::Key) -> Result<&CompactEntry, CompactTokenError> {
        match &self.slot(key)?.state {
            CompactSlotState::Occupied(entry) => Ok(entry),
            CompactSlotState::Vacant | CompactSlotState::Tombstoned => {
                Err(CompactTokenError::StaleGeneration)
            }
        }
    }

    fn entry_mut(&mut self, key: P::Key) -> Result<&mut CompactEntry, CompactTokenError> {
        match &mut self.slot_mut(key)?.state {
            CompactSlotState::Occupied(entry) => Ok(entry),
            CompactSlotState::Vacant | CompactSlotState::Tombstoned => {
                Err(CompactTokenError::StaleGeneration)
            }
        }
    }

    fn allocate_slot(&mut self, entry: CompactEntry) -> Result<P::Key, CompactTokenError> {
        let next_occupied_count = self
            .occupied_count
            .checked_add(1)
            .ok_or(CompactTokenError::CounterOverflow)?;
        while let Some(absolute) = self.free_slots.pop() {
            let key = {
                let segment = usize::try_from(absolute / u64::from(self.limits.slots_per_segment))
                    .expect("bounded segment index fits usize");
                let offset = usize::try_from(absolute % u64::from(self.limits.slots_per_segment))
                    .expect("bounded slot index fits usize");
                let slot = &mut self.segments[segment][offset];
                if !matches!(slot.state, CompactSlotState::Vacant) {
                    continue;
                }
                let key = P::key(absolute, slot.generation)
                    .expect("validated geometry and live generation form a key");
                slot.state = CompactSlotState::Occupied(entry);
                key
            };
            self.commit_occupied_count(next_occupied_count);
            return Ok(key);
        }

        let slots_per_segment = u64::from(self.limits.slots_per_segment);
        for segment_index in 0..self.segments.len() {
            for slot_index in 0..self.segments[segment_index].len() {
                if !matches!(
                    self.segments[segment_index][slot_index].state,
                    CompactSlotState::Vacant
                ) {
                    continue;
                }
                let absolute = u64::try_from(segment_index)
                    .expect("bounded segment index fits")
                    .checked_mul(slots_per_segment)
                    .and_then(|base| {
                        base.checked_add(
                            u64::try_from(slot_index).expect("bounded slot index fits"),
                        )
                    })
                    .expect("validated compact-table geometry fits u64");
                let generation = self.segments[segment_index][slot_index].generation;
                let key = P::key(absolute, generation)
                    .expect("validated geometry and live generation form a key");
                self.segments[segment_index][slot_index].state = CompactSlotState::Occupied(entry);
                self.commit_occupied_count(next_occupied_count);
                return Ok(key);
            }
        }

        if self.segments.len() >= self.limits.max_segments as usize {
            return Err(CompactTokenError::SlotCapacity);
        }
        let segment_index = self.segments.len();
        let slot_capacity = usize::try_from(self.limits.slots_per_segment)
            .expect("validated slot count fits usize");
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(slot_capacity)
            .map_err(|_| CompactTokenError::AllocationFailed)?;
        for _ in 0..self.limits.slots_per_segment {
            slots.push(CompactSlot {
                generation: self.generation_seed,
                state: CompactSlotState::Vacant,
            });
        }
        let next_memory = self
            .memory_ledger
            .with_added_shared_bytes(segment_capacity_bytes::<P>(slots.capacity())?)?;
        self.segments.push(slots);
        self.memory_ledger = next_memory;
        let absolute = u64::try_from(segment_index)
            .expect("bounded segment index fits")
            .checked_mul(slots_per_segment)
            .expect("validated compact-table geometry fits u64");
        let generation = self.segments[segment_index][0].generation;
        let key = P::key(absolute, generation)
            .expect("validated geometry and live generation form a key");
        self.segments[segment_index][0].state = CompactSlotState::Occupied(entry);
        self.commit_occupied_count(next_occupied_count);
        Ok(key)
    }

    fn commit_occupied_count(&mut self, next: u64) {
        self.occupied_count = next;
        self.ledger.peak_occupied_bindings = self.ledger.peak_occupied_bindings.max(next);
    }

    fn reclaim(&mut self, key: P::Key) -> Result<(), CompactTokenError> {
        let absolute = P::slot(key);
        let entry = self.entry(key)?;
        if !matches!(entry.state, BindingState::Purging) {
            return Err(CompactTokenError::IllegalTransition);
        }
        if !entry.holders.is_empty() {
            return Err(CompactTokenError::IllegalTransition);
        }
        let route_index = entry.route_index as usize;
        let module = entry.module;
        let route = self
            .routes
            .get(route_index)
            .ok_or(CompactTokenError::IllegalTransition)?;
        if route.module != module || (route.current != Some(key) && route.old != Some(key)) {
            return Err(CompactTokenError::IllegalTransition);
        }
        let next_occupied_count = self
            .occupied_count
            .checked_sub(1)
            .ok_or(CompactTokenError::IllegalTransition)?;

        self.clear_route_key(route_index, key);
        let segment = usize::try_from(absolute / u64::from(self.limits.slots_per_segment))
            .expect("authenticated slot segment fits usize");
        let offset = usize::try_from(absolute % u64::from(self.limits.slots_per_segment))
            .expect("authenticated slot offset fits usize");
        let slot = self
            .segments
            .get_mut(segment)
            .and_then(|slots| slots.get_mut(offset))
            .expect("authenticated reclaim slot remains resident");
        debug_assert_eq!(slot.generation, P::key_generation(key));
        let next_generation = P::next_generation(slot.generation);
        let old = core::mem::replace(&mut slot.state, CompactSlotState::Tombstoned);
        let CompactSlotState::Occupied(entry) = old else {
            unreachable!("authenticated reclaim key names an occupied slot")
        };
        drop(entry);
        if let Some(next_generation) = next_generation {
            slot.generation = next_generation;
            slot.state = CompactSlotState::Vacant;
            if self.free_slots.len() < self.limits.max_free_slots as usize {
                self.free_slots.push(absolute);
            }
        } else {
            compact_ledger_inc!(self.ledger, generation_tombstones);
        }
        self.occupied_count = next_occupied_count;
        compact_ledger_inc!(self.ledger, logical_binding_reclaims);
        self.finish_close_if_empty();
        Ok(())
    }

    fn clear_route_key(&mut self, route_index: usize, key: P::Key) {
        let route = &mut self.routes[route_index];
        if route.current == Some(key) {
            route.current = None;
        } else {
            debug_assert_eq!(route.old, Some(key));
            route.old = None;
        }
        let remaining_references =
            u64::from(route.current.is_some()) + u64::from(route.old.is_some());
        let CompactRouteEpoch::Live(epoch) = route.epoch else {
            unreachable!("an exhausted route cannot retain a binding")
        };
        let next = epoch
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .expect("publication reserves one epoch advance for every retained binding");
        if remaining_references == 0 && next.get() == u64::MAX {
            route.epoch = CompactRouteEpoch::Exhausted;
            compact_ledger_inc!(self.ledger, route_tombstones);
        } else {
            debug_assert!(next.get().checked_add(remaining_references).is_some());
            route.epoch = CompactRouteEpoch::Live(next);
        }
    }

    fn observed_occupied_slots(&self) -> usize {
        self.segments
            .iter()
            .map(|segment| {
                segment
                    .iter()
                    .filter(|slot| matches!(slot.state, CompactSlotState::Occupied(_)))
                    .count()
            })
            .sum()
    }

    fn finish_close_if_empty(&mut self) {
        if self.lifecycle == VmLifecycle::Closing && self.occupied_count == 0 {
            self.lifecycle = VmLifecycle::Closed;
            compact_ledger_inc!(self.ledger, close_completions);
        }
    }

    fn snapshot(&self) -> CompactTableSnapshot {
        let mut current_bindings = 0_u64;
        let mut old_bindings = 0_u64;
        let mut soft_purge_checking_bindings = 0_u64;
        let mut purge_bindings = 0_u64;
        let mut state_accounting_saturated = false;
        let mut quiescence = BindingQuiescence::default();
        let mut live_holders = 0_u64;
        let mut holder_accounting_saturated = false;
        let mut holder_phase_counts_match = true;
        for segment in &self.segments {
            for slot in segment.iter() {
                let CompactSlotState::Occupied(entry) = &slot.state else {
                    continue;
                };
                let count = match entry.state {
                    BindingState::Current => &mut current_bindings,
                    BindingState::Old => &mut old_bindings,
                    BindingState::SoftPurgeChecking => &mut soft_purge_checking_bindings,
                    BindingState::Purging | BindingState::Retired => &mut purge_bindings,
                };
                checked_accumulate(count, 1, &mut state_accounting_saturated);
                let holders = entry.holders;
                checked_accumulate(
                    &mut live_holders,
                    holders.total(),
                    &mut holder_accounting_saturated,
                );
                holder_phase_counts_match &= holders.phases_checked() == Some(holders.total());
                let entry_quiescence = holders.as_quiescence();
                for (total, amount) in [
                    (&mut quiescence.active, entry_quiescence.active),
                    (&mut quiescence.suspended, entry_quiescence.suspended),
                    (&mut quiescence.exit_records, entry_quiescence.exit_records),
                    (&mut quiescence.statepoints, entry_quiescence.statepoints),
                    (
                        &mut quiescence.exact_generation_references,
                        entry_quiescence.exact_generation_references,
                    ),
                ] {
                    checked_accumulate(total, amount, &mut holder_accounting_saturated);
                }
                let _ = (&entry.text, entry.module, entry.binding_generation);
            }
        }
        let tombstoned_slots = self
            .segments
            .iter()
            .flat_map(|segment| segment.iter())
            .filter(|slot| matches!(slot.state, CompactSlotState::Tombstoned))
            .count();
        let tombstoned_routes = self
            .routes
            .iter()
            .filter(|route| route.epoch == CompactRouteEpoch::Exhausted)
            .count();
        let allocated_slots = self
            .segments
            .len()
            .checked_mul(self.limits.slots_per_segment as usize);
        let (allocated_slots, allocated_slots_saturated) = allocated_slots
            .and_then(|slots| u64::try_from(slots).ok())
            .map_or((u64::MAX, true), |slots| (slots, false));
        state_accounting_saturated |= allocated_slots_saturated;
        let observed_occupied_slots =
            u64::try_from(self.observed_occupied_slots()).unwrap_or(u64::MAX);
        let occupied_count_matches_scan = observed_occupied_slots == self.occupied_count;
        let publication_tokens_not_locally_classified = self
            .ledger
            .owned_publication_tokens_consumed
            .checked_add(self.ledger.publication_tokens_explicitly_abandoned)
            .and_then(|classified| {
                self.ledger
                    .publication_tokens_prepared
                    .checked_sub(classified)
            });
        CompactTableSnapshot {
            id: self.id,
            policy: P::NAME,
            selected_for_production: false,
            lifecycle: self.lifecycle,
            limits: self.limits,
            state_ledger: self.ledger.clone(),
            holder_ledger: self.holder_ledger.clone(),
            current_bindings,
            old_bindings,
            soft_purge_checking_bindings,
            purge_bindings,
            publication_tokens_not_locally_classified,
            publication_token_adjudication_complete: publication_tokens_not_locally_classified
                == Some(0),
            route_count: u64::try_from(self.routes.len()).unwrap_or(u64::MAX),
            tombstoned_routes: u64::try_from(tombstoned_routes).unwrap_or(u64::MAX),
            allocated_segments: u64::try_from(self.segments.len()).unwrap_or(u64::MAX),
            allocated_slots,
            logically_resident_bindings: self.occupied_count,
            tombstoned_slots: u64::try_from(tombstoned_slots).unwrap_or(u64::MAX),
            free_list_len: u64::try_from(self.free_slots.len()).unwrap_or(u64::MAX),
            state_accounting_saturated,
            occupied_count_matches_scan,
            quiescence,
            live_holders: self.live_holder_count,
            holder_accounting_saturated,
            holder_phase_counts_match: holder_phase_counts_match
                && live_holders == self.live_holder_count,
        }
    }
}

/// State-only snapshot of one bounded publication and route table.
///
/// Logical reclamation removes an entry from its slot and drops the table's
/// text reference and binding lease. A [`CompactBindingRef`] can still retain
/// the shared table `Arc`, and unrelated `TextArtifactRef` clones can still
/// retain text. This snapshot therefore makes no claim that either allocation
/// has been physically freed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactTableSnapshot {
    /// Public identity of this table allocation.
    pub id: BindingTableId,
    /// Sealed slot-key policy used by this table.
    pub policy: &'static str,
    /// This shadow protocol has not been selected for production.
    pub selected_for_production: bool,
    /// Open before close, closed once all holder-gated entries are reclaimed.
    pub lifecycle: VmLifecycle,
    /// Fixed admission bounds used by all structural capacity equations.
    pub limits: CompactTableLimits,
    /// State events whose equations are checked by `state_ledger_conserves`.
    pub state_ledger: CompactStateLedger,
    /// Holder events whose equations are checked by `holder_ledger_conserves`.
    pub holder_ledger: CompactHolderLedger,
    /// Resident entries whose state is current.
    pub current_bindings: u64,
    /// Resident entries whose state is old.
    pub old_bindings: u64,
    /// Resident old entries between begin and finish soft purge.
    pub soft_purge_checking_bindings: u64,
    /// Resident purging entries waiting for their final holder.
    pub purge_bindings: u64,
    /// Prepared tokens still live, dropped implicitly, or consumed by a
    /// sibling table. Plain token drop intentionally performs no table work.
    pub publication_tokens_not_locally_classified: Option<u64>,
    pub publication_token_adjudication_complete: bool,
    /// Stable module routes allocated, including tombstoned routes.
    pub route_count: u64,
    /// Routes whose terminal epoch has been consumed after their last clear.
    pub tombstoned_routes: u64,
    /// Slot segments allocated so far.
    pub allocated_segments: u64,
    /// `allocated_segments * limits.slots_per_segment`, checked for overflow.
    pub allocated_slots: u64,
    /// Entries currently present in slots.
    pub logically_resident_bindings: u64,
    /// Reclaimed slots that could not advance their generation.
    pub tombstoned_slots: u64,
    /// Reusable vacant slots currently named by the bounded free list.
    pub free_list_len: u64,
    /// True when a derived state count could not be represented exactly.
    pub state_accounting_saturated: bool,
    /// Whether the maintained resident count equals a diagnostic slot scan.
    pub occupied_count_matches_scan: bool,
    /// Live holders classified by authority phase.
    pub quiescence: BindingQuiescence,
    /// Maintained holder totals summed across resident bindings.
    pub live_holders: u64,
    /// True when a derived holder count could not be represented exactly.
    pub holder_accounting_saturated: bool,
    /// Whether every per-binding total equals its phase sum.
    pub holder_phase_counts_match: bool,
}

impl CompactTableSnapshot {
    /// Checks only the state-ledger equations documented by this snapshot.
    ///
    /// This method says nothing about operation cost, lock traffic, reference
    /// traffic, or physical allocation lifetime.
    pub fn state_ledger_conserves(&self) -> bool {
        let ledger = &self.state_ledger;
        let resident_states = self
            .current_bindings
            .checked_add(self.old_bindings)
            .and_then(|total| total.checked_add(self.soft_purge_checking_bindings))
            .and_then(|total| total.checked_add(self.purge_bindings));
        let classified_prepares = ledger
            .publication_tokens_prepared
            .checked_add(ledger.publication_token_prepare_rejections);
        let classified_publications = ledger
            .publications
            .checked_add(ledger.publication_rejections);
        let classified_tokens = ledger
            .owned_publication_tokens_consumed
            .checked_add(ledger.publication_tokens_explicitly_abandoned)
            .and_then(|classified| {
                classified.checked_add(self.publication_tokens_not_locally_classified?)
            });
        let retirement_commits = ledger
            .soft_purge_commits
            .checked_add(ledger.hard_purge_commits)
            .and_then(|total| total.checked_add(ledger.current_unloads))
            .and_then(|total| total.checked_add(ledger.close_logical_reclaims));
        let classified_soft_purge_checks = ledger
            .soft_purge_commits
            .checked_add(ledger.soft_purge_aborts)
            .and_then(|total| total.checked_add(ledger.soft_purge_close_supersessions))
            .and_then(|total| total.checked_add(self.soft_purge_checking_bindings));
        let lifecycle_matches_close_ledger = match self.lifecycle {
            VmLifecycle::Open => ledger.close_begins == 0 && ledger.close_completions == 0,
            VmLifecycle::Closing => ledger.close_begins == 1 && ledger.close_completions == 0,
            VmLifecycle::Closed => ledger.close_begins == 1 && ledger.close_completions == 1,
        };

        !ledger.saturated
            && !self.state_accounting_saturated
            && !self.selected_for_production
            && self.occupied_count_matches_scan
            && self.publication_token_adjudication_complete
            && classified_prepares == Some(ledger.publication_token_prepare_attempts)
            && classified_publications == Some(ledger.publication_attempts)
            && classified_tokens == Some(ledger.publication_tokens_prepared)
            && ledger.prepare_route_headroom_rejections
                <= ledger.publication_token_prepare_rejections
            && ledger.stale_publication_rejections <= ledger.publication_rejections
            && ledger.foreign_publication_rejections <= ledger.publication_rejections
            && ledger.publication_route_headroom_rejections <= ledger.publication_rejections
            && ledger.reloads <= ledger.publications
            && ledger
                .logical_binding_reclaims
                .checked_add(self.purge_bindings)
                == retirement_commits
            && classified_soft_purge_checks == Some(ledger.soft_purge_checks)
            && ledger
                .logical_binding_reclaims
                .checked_add(self.logically_resident_bindings)
                == Some(ledger.publications)
            && resident_states == Some(self.logically_resident_bindings)
            && ledger.generation_tombstones == self.tombstoned_slots
            && ledger.route_tombstones == self.tombstoned_routes
            && lifecycle_matches_close_ledger
            && ledger.peak_occupied_bindings >= self.logically_resident_bindings
            && u64::from(self.limits.max_segments)
                .checked_mul(u64::from(self.limits.slots_per_segment))
                .is_some_and(|capacity| self.logically_resident_bindings <= capacity)
            && self.allocated_segments <= u64::from(self.limits.max_segments)
            && self.route_count <= u64::from(self.limits.max_routes)
            && self.tombstoned_routes <= self.route_count
            && self.free_list_len <= u64::from(self.limits.max_free_slots)
    }

    /// Checks authority acquisition, phase, owner, and release conservation.
    pub fn holder_ledger_conserves(&self) -> bool {
        let ledger = &self.holder_ledger;
        let phase_total = self
            .quiescence
            .active
            .checked_add(self.quiescence.suspended)
            .and_then(|total| total.checked_add(self.quiescence.exit_records))
            .and_then(|total| total.checked_add(self.quiescence.statepoints))
            .and_then(|total| total.checked_add(self.quiescence.exact_generation_references));
        let classified_acquire_attempts = ledger
            .holder_acquires
            .checked_add(ledger.holder_acquire_rejections);
        let classified_transfer_attempts = ledger
            .holder_transfers
            .checked_add(ledger.holder_transfer_rejections);
        let classified_transfers = ledger
            .active_to_suspended
            .checked_add(ledger.suspended_to_active)
            .and_then(|total| total.checked_add(ledger.active_to_exit));
        let live_stopped = self
            .quiescence
            .suspended
            .checked_add(self.quiescence.exit_records);

        !ledger.saturated
            && !self.holder_accounting_saturated
            && self.holder_phase_counts_match
            && phase_total == Some(self.live_holders)
            && classified_acquire_attempts == Some(ledger.holder_acquire_attempts)
            && classified_transfer_attempts == Some(ledger.holder_transfer_attempts)
            && classified_transfers == Some(ledger.holder_transfers)
            && ledger.holder_releases.checked_add(self.live_holders) == Some(ledger.holder_acquires)
            && live_stopped.and_then(|live| ledger.stopped_owners_released.checked_add(live))
                == Some(ledger.stopped_owners_created)
            && ledger
                .statepoint_owners_released
                .checked_add(self.quiescence.statepoints)
                == Some(ledger.statepoint_owners_created)
            && ledger
                .exact_generation_owners_released
                .checked_add(self.quiescence.exact_generation_references)
                == Some(ledger.exact_generation_owners_created)
            && ledger.peak_live_holders >= self.live_holders
    }
}
