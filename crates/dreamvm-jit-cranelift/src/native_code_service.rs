//! VM-local ownership of sealed native text and exact generation bindings.
//!
//! Each runtime factory builds one lifecycle service. The selected executor
//! holds a weak handle to that same owner, submits bounded preparation and
//! binds retained artifacts under the original CodeServer. Machine invocation
//! stays private to the direct feature and original scheduler run capsule.
//! Close retires directories while active owners retain their exact products.

#[cfg(feature = "execution-word-jit")]
pub(crate) mod execution_word_invocation;
#[cfg(feature = "nested-native-callers-consumer")]
pub use execution_word_invocation::nested_native_callers_benchmark;
#[cfg(feature = "execution-word-jit")]
pub use execution_word_invocation::selected_native_code_service_factory;

use std::collections::HashMap;
use std::fmt;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{BeamSourceIdentity, DreamModule};
use dreamvm_loader::RawBeamSha256;
use dreamvm_native_code::{
    ArtifactKeyDigest, NativeCodeBackendWitness, NativeCodeServiceBackendFactory,
    NativeCodeServiceFactory, NativeCodeServiceLifecycle, VmNativeTextBudgetDimension,
    VmNativeTextLimits, VmNativeTextPlan, VmNativeTextPrebuildDeclaration, VmNativeTextReservation,
    VmNativeTextReservationError, VmNativeTextRetainedActual,
};

use crate::compiler::integer_text_provider::{
    IntegerTextProviderError, PreparedIntegerTextArtifactBuild,
};
use dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints;

#[cfg(any(test, feature = "scoped-term-control-jit"))]
use crate::safe_artifact_loader::load_static_module_artifact_for_store;
use crate::safe_artifact_loader::{
    ArtifactAccountingScope, TextArtifact, budget_actuals, text_artifact_digest,
};
#[cfg(test)]
use crate::text_artifact_observation::TextArtifactAccountingObservation;
use crate::text_artifact_observation::TextArtifactBudgetActuals;

#[cfg(all(test, feature = "scoped-term-control-jit"))]
std::thread_local! {
    static TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
fn reset_term_control_head_directory_lookups() {
    TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS.set(0);
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
fn term_control_head_directory_lookups() -> u64 {
    TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS.get()
}

/// Build a reusable composition factory which creates one fresh service per
/// finalized VM plan.
#[doc(hidden)]
pub fn native_code_service_factory() -> NativeCodeServiceFactory {
    NativeCodeServiceFactory::new(CraneliftNativeCodeServiceFactory)
}

/// Construct the runtime service policy for the directly compiled backend.
///
/// Generated execution is paired when this crate's direct default
/// `execution-word-jit` feature is compiled. Otherwise the existing owner
/// supplies lifecycle and preparation without an execution provider.
#[doc(hidden)]
pub fn runtime_native_code_service_factory() -> dreamvm_sched::SelectedNativeServiceFactory {
    #[cfg(feature = "execution-word-jit")]
    {
        selected_native_code_service_factory()
    }
    #[cfg(not(feature = "execution-word-jit"))]
    {
        native_code_service_factory().into()
    }
}

/// Report the actual direct backend feature for runtime identity composition.
/// This observation grants no artifact, generation, or invocation capability.
#[doc(hidden)]
pub const fn execution_word_jit_is_compiled() -> bool {
    cfg!(feature = "execution-word-jit")
}

struct CraneliftNativeCodeServiceFactory;

impl NativeCodeServiceBackendFactory for CraneliftNativeCodeServiceFactory {
    fn build(
        &self,
        plan: Arc<VmNativeTextPlan>,
        witness: NativeCodeBackendWitness,
    ) -> Box<dyn NativeCodeServiceLifecycle> {
        Box::new(NativeCodeService::new(plan, witness))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceLifecycle {
    Open,
    Closing,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeTextTerminal {
    Owned,
    InvalidSourceIdentity,
    Capacity(VmNativeTextBudgetDimension),
    AttemptExhausted,
    StoreClosed,
    WorkerUnavailable,
    BackendRejected,
    NoDefinitions,
    ActualExceedsDeclaration,
    WorkerPanicked,
    Abandoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitResolution {
    Pending,
    Terminal(NativeTextTerminal),
}

enum NativeTextRequest {
    Owned,
    Pending(BuildWaiter),
    Bypass(NativeTextTerminal),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct NativeCodeServiceCounters {
    saturated: bool,
    requests: u64,
    owned_hits: u64,
    misses: u64,
    builders_admitted: u64,
    build_joiners: u64,
    duplicate_builds_avoided: u64,
    capacity_refusals: u64,
    invalid_source_refusals: u64,
    closed_refusals: u64,
    worker_refusals: u64,
    build_successes: u64,
    build_rejections: u64,
    worker_panics: u64,
    abandoned_builds: u64,
    close_terminals: u64,
    outcome_slots_acquired: u64,
    outcome_slots_released: u64,
    waiter_reservations_acquired: u64,
    waiter_reservations_released: u64,
}

macro_rules! increment_counter {
    ($counters:expr, $field:ident) => {{
        if let Some(next) = $counters.$field.checked_add(1) {
            $counters.$field = next;
        } else {
            $counters.$field = u64::MAX;
            $counters.saturated = true;
        }
    }};
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StorePhysicalSnapshot {
    // Exact requested payload bytes for the fixed slot vectors. Allocator
    // rounding and every other container allocation are typed unavailable
    // below rather than inferred from Rust layout.
    entry_slot_payload_bytes_created: u64,
    entry_slot_payload_bytes_released: u64,
    outcome_slot_payload_bytes_created: u64,
    outcome_slot_payload_bytes_released: u64,
    binding_directory_bytes_created: u64,
    binding_directory_bytes_released: u64,
    #[cfg(feature = "execution-word-jit")]
    cold_directory_bytes_created: u64,
    #[cfg(feature = "execution-word-jit")]
    cold_directory_bytes_released: u64,
    entry_slot_capacity: usize,
    outcome_slot_capacity: usize,
    free_entry_slot_capacity: usize,
    free_outcome_slot_capacity: usize,
    outcome_receipt_allocation_ceiling: usize,
    source_index_capacity: usize,
    artifact_index_capacity: usize,
    outcome_receipt_bytes: StoreByteMeasurement,
    source_index_bucket_bytes: StoreByteMeasurement,
    artifact_index_bucket_bytes: StoreByteMeasurement,
    free_entry_slot_bytes: StoreByteMeasurement,
    free_outcome_slot_bytes: StoreByteMeasurement,
    allocator_and_container_overhead_bytes: StoreByteMeasurement,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum StoreByteMeasurement {
    #[default]
    Uninitialized,
    Unavailable(StoreByteUnavailableReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreByteUnavailableReason {
    OutcomeReceiptArcAllocation,
    HashMapBucketAllocation,
    FreeSlotVectorAllocation,
    AllocatorAndContainerOverhead,
}

#[derive(Clone, Default)]
struct StorePhysicalAccounting {
    snapshot: Arc<Mutex<StorePhysicalSnapshot>>,
}

#[derive(Clone, Copy)]
struct StoreBoundedAllocationShape {
    entry_slot_payload_bytes: u64,
    outcome_slot_payload_bytes: u64,
    entry_slot_capacity: usize,
    outcome_slot_capacity: usize,
    free_entry_slot_capacity: usize,
    free_outcome_slot_capacity: usize,
    source_index_capacity: usize,
    artifact_index_capacity: usize,
}

impl StorePhysicalAccounting {
    fn record_creation(&self, shape: StoreBoundedAllocationShape) {
        let mut snapshot = lock(&self.snapshot);
        snapshot.entry_slot_payload_bytes_created = shape.entry_slot_payload_bytes;
        snapshot.outcome_slot_payload_bytes_created = shape.outcome_slot_payload_bytes;
        snapshot.entry_slot_capacity = shape.entry_slot_capacity;
        snapshot.outcome_slot_capacity = shape.outcome_slot_capacity;
        snapshot.free_entry_slot_capacity = shape.free_entry_slot_capacity;
        snapshot.free_outcome_slot_capacity = shape.free_outcome_slot_capacity;
        snapshot.outcome_receipt_allocation_ceiling = shape.outcome_slot_capacity;
        snapshot.source_index_capacity = shape.source_index_capacity;
        snapshot.artifact_index_capacity = shape.artifact_index_capacity;
        snapshot.outcome_receipt_bytes = StoreByteMeasurement::Unavailable(
            StoreByteUnavailableReason::OutcomeReceiptArcAllocation,
        );
        snapshot.source_index_bucket_bytes =
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::HashMapBucketAllocation);
        snapshot.artifact_index_bucket_bytes =
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::HashMapBucketAllocation);
        snapshot.free_entry_slot_bytes =
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::FreeSlotVectorAllocation);
        snapshot.free_outcome_slot_bytes =
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::FreeSlotVectorAllocation);
        snapshot.allocator_and_container_overhead_bytes = StoreByteMeasurement::Unavailable(
            StoreByteUnavailableReason::AllocatorAndContainerOverhead,
        );
    }

    fn record_binding_directory_creation(&self, bytes: u64) {
        lock(&self.snapshot).binding_directory_bytes_created = bytes;
    }
    fn record_binding_directory_release(&self, bytes: u64) {
        lock(&self.snapshot).binding_directory_bytes_released = bytes;
    }
    fn record_state_release(&self) {
        let mut snapshot = lock(&self.snapshot);
        snapshot.entry_slot_payload_bytes_released = snapshot.entry_slot_payload_bytes_created;
        snapshot.outcome_slot_payload_bytes_released = snapshot.outcome_slot_payload_bytes_created;
    }

    #[cfg(feature = "execution-word-jit")]
    fn record_cold_directory_creation(&self, bytes: u64) {
        lock(&self.snapshot).cold_directory_bytes_created = bytes;
    }
    #[cfg(feature = "execution-word-jit")]
    fn record_cold_directory_release(&self, bytes: u64) {
        lock(&self.snapshot).cold_directory_bytes_released = bytes;
    }

    #[cfg(test)]
    fn snapshot(&self) -> StorePhysicalSnapshot {
        *lock(&self.snapshot)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BuildProductAccountingSnapshot {
    generation_owner_metadata_bytes_created: u64,
    generation_owner_metadata_bytes_released: u64,
    binding_view_metadata_bytes_created: u64,
    binding_view_metadata_bytes_released: u64,
    saturated: bool,
    products_created: u64,
    products_released: u64,
    text_mapped_bytes_created: u64,
    text_mapped_bytes_released: u64,
    material_mapped_bytes_created: u64,
    material_mapped_bytes_released: u64,
    metadata_bytes_created: u64,
    metadata_bytes_released: u64,
    historical_transient_peak_samples: u64,
    historical_transient_peak_bytes: u64,
}

#[derive(Clone, Default)]
struct BuildProductAccounting {
    snapshot: Arc<Mutex<BuildProductAccountingSnapshot>>,
}

impl BuildProductAccounting {
    fn record_creation(&self, actual: BuildActual) {
        // Mapped and metadata extents remain live with the sealed product.
        // P2's transient peak happened during the completed build, so retain
        // it only as historical evidence and never manufacture a live/release
        // lifetime for it here.
        let mut snapshot = lock(&self.snapshot);
        add_product_accounting(&mut snapshot, |state| &mut state.products_created, 1);
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.text_mapped_bytes_created,
            actual.retained.text_mapped_bytes(),
        );
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.material_mapped_bytes_created,
            actual.retained.material_mapped_bytes(),
        );
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.metadata_bytes_created,
            actual.retained.metadata_bytes(),
        );
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.historical_transient_peak_samples,
            1,
        );
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.historical_transient_peak_bytes,
            actual.transient_build_bytes,
        );
    }

    fn record_generation_owner_creation(&self, bytes: u64) {
        let mut snapshot = lock(&self.snapshot);
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.generation_owner_metadata_bytes_created,
            bytes,
        );
    }
    fn record_generation_owner_release(&self, bytes: u64) {
        let mut snapshot = lock(&self.snapshot);
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.generation_owner_metadata_bytes_released,
            bytes,
        );
    }

    fn record_binding_view_creation(&self, bytes: u64) {
        let mut snapshot = lock(&self.snapshot);
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.binding_view_metadata_bytes_created,
            bytes,
        );
    }
    fn record_binding_view_release(&self, bytes: u64) {
        let mut snapshot = lock(&self.snapshot);
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.binding_view_metadata_bytes_released,
            bytes,
        );
    }

    fn record_release(&self, actual: BuildActual) {
        let mut snapshot = lock(&self.snapshot);
        add_product_accounting(&mut snapshot, |state| &mut state.products_released, 1);
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.text_mapped_bytes_released,
            actual.retained.text_mapped_bytes(),
        );
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.material_mapped_bytes_released,
            actual.retained.material_mapped_bytes(),
        );
        add_product_accounting(
            &mut snapshot,
            |state| &mut state.metadata_bytes_released,
            actual.retained.metadata_bytes(),
        );
    }

    #[cfg(test)]
    fn snapshot(&self) -> BuildProductAccountingSnapshot {
        *lock(&self.snapshot)
    }
}

fn add_product_accounting(
    snapshot: &mut BuildProductAccountingSnapshot,
    field: impl FnOnce(&mut BuildProductAccountingSnapshot) -> &mut u64,
    amount: u64,
) {
    let saturated = {
        let field = field(snapshot);
        if let Some(next) = field.checked_add(amount) {
            *field = next;
            false
        } else {
            *field = u64::MAX;
            true
        }
    };
    if saturated {
        snapshot.saturated = true;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildAttempt(u64);

struct BuildOutcome {
    attempt: BuildAttempt,
    joiners: usize,
    receipt: Arc<OutcomeReceipt>,
}

/// Caller-owned terminal receipt detached from all service authority.
///
/// The receipt is count-bounded by terminal-outcome admission. It contains no
/// service, store, worker, artifact, reservation, or accounting handle, so a
/// receipt retained across VM teardown pins none of those lifetimes.
struct OutcomeReceipt {
    terminal: Mutex<Option<NativeTextTerminal>>,
}

impl OutcomeReceipt {
    fn pending() -> Self {
        Self {
            terminal: Mutex::new(None),
        }
    }

    fn resolve(&self, terminal: NativeTextTerminal) {
        let mut resolution = lock(&self.terminal);
        assert!(
            resolution.is_none(),
            "one admitted build has exactly one terminal"
        );
        *resolution = Some(terminal);
    }

    fn resolution(&self) -> WaitResolution {
        lock(&self.terminal).map_or(WaitResolution::Pending, WaitResolution::Terminal)
    }

    fn is_resolved(&self) -> bool {
        lock(&self.terminal).is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct AdmissionIdentity {
    source: RawBeamSha256,
    integer_head: Option<(usize, u32)>,
    #[cfg(any(
        feature = "scoped-term-control-jit",
        feature = "scoped-transaction-jit"
    ))]
    canonical: Option<ArtifactKeyDigest>,
    #[cfg(any(
        feature = "scoped-term-control-jit",
        feature = "scoped-transaction-jit"
    ))]
    term_head: Option<(usize, u32)>,
    #[cfg(any(
        feature = "scoped-term-control-jit",
        feature = "scoped-transaction-jit"
    ))]
    product: Option<dreamvm_native_code::NativeExecutionProduct>,
}
impl AdmissionIdentity {
    fn integer_head(source: RawBeamSha256, entry_ip: usize, arity: u32) -> Self {
        Self {
            integer_head: Some((entry_ip, arity)),
            ..Self::integer(source)
        }
    }
    fn integer(source: RawBeamSha256) -> Self {
        Self {
            source,
            integer_head: None,
            #[cfg(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            ))]
            canonical: None,
            #[cfg(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            ))]
            term_head: None,
            #[cfg(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            ))]
            product: None,
        }
    }
}

struct Entry {
    identity: AdmissionIdentity,
    attempt: BuildAttempt,
    state: EntryState,
}

enum EntryState {
    Building {
        declaration: VmNativeTextPrebuildDeclaration,
        outcome_slot: usize,
    },
    Owned {
        artifact_key: ArtifactKeyDigest,
        product: BuildProduct,
    },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SelectedBindingError {
    #[error("selected native service has closed")]
    Closed,
    #[error("selected native artifact is not yet owned")]
    Unavailable,
    #[error("selected native binding control exceeds its configured capacity")]
    Capacity,
    #[error("selected packet does not bind the exact activated module")]
    Source,
    #[error("selected generation admission refused: {0}")]
    Generation(dreamvm_code_server::NativeGenerationBindingRejection),
}

#[cfg(feature = "execution-word-jit")]
const INTEGER_COLD_OBSERVATIONS: u8 = 8;
#[cfg(feature = "execution-word-jit")]
const COLD_ENTRY_RECLAIM_BATCH: usize = 32;
/// Whether the cold directory records a refusal of this entry that nothing
/// later changes: its policy row is settled, or the whole source has no
/// definitions to compile. A row still observing or waiting on a build is not.
#[cfg(feature = "execution-word-jit")]
fn cold_refusal_is_final(
    state: &StoreState,
    callable: &dreamvm_code_server::CallableGenerationLease,
    source: RawBeamSha256,
    entry_ip: usize,
    arity: u32,
    product: dreamvm_native_code::NativeExecutionProduct,
) -> bool {
    let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
    let settled = state.cold_entries[range].iter().flatten().any(|row| {
        row.generation.matches(callable)
            && matches!(
                row.policy,
                ColdEntryPolicy::NoDefinitions | ColdEntryPolicy::UnsupportedHead
            )
    });
    if settled {
        return true;
    }
    let start = state
        .cold_entries
        .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source < source));
    let end = start
        + state.cold_entries[start..]
            .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source == source));
    state.cold_entries[start..end].iter().flatten().any(|row| {
        row.product() == product
            && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
            && row.generation.matches(callable)
    })
}

#[cfg(feature = "execution-word-jit")]
enum IntegerEntryProbe {
    Ready,
    Request,
    /// Not eligible now; a later call may be (still observing, or building).
    Declined,
    /// Never eligible for this callable generation: its refusal is recorded
    /// and its text cannot change, so the caller may stop asking.
    DeclinedForGeneration,
}

#[cfg(feature = "execution-word-jit")]
#[derive(Clone, Copy)]
enum ColdEntryPolicy {
    Observing,
    UnsupportedHead,
    Pending,
    InterpreterOnly,
    NoDefinitions,
}
#[cfg(feature = "execution-word-jit")]
struct ColdEntryObservation {
    #[cfg(any(
        feature = "scoped-term-control-jit",
        feature = "scoped-transaction-jit"
    ))]
    product: dreamvm_native_code::NativeExecutionProduct,
    generation: dreamvm_code_server::CallableGenerationObserver,
    source: RawBeamSha256,
    entry_ip: usize,
    arity: u32,
    count: u8,
    policy: ColdEntryPolicy,
}
#[cfg(feature = "execution-word-jit")]
impl ColdEntryObservation {
    fn product(&self) -> dreamvm_native_code::NativeExecutionProduct {
        #[cfg(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        ))]
        {
            self.product
        }
        #[cfg(not(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        )))]
        {
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT
        }
    }
}
#[cfg(feature = "execution-word-jit")]
fn cold_entry_range(
    entries: &[Option<ColdEntryObservation>],
    source: RawBeamSha256,
    entry_ip: usize,
    arity: u32,
) -> core::ops::Range<usize> {
    cold_product_range(
        entries,
        source,
        entry_ip,
        arity,
        crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
    )
}
#[cfg(feature = "execution-word-jit")]
fn cold_product_range(
    entries: &[Option<ColdEntryObservation>],
    source: RawBeamSha256,
    entry_ip: usize,
    arity: u32,
    product: dreamvm_native_code::NativeExecutionProduct,
) -> core::ops::Range<usize> {
    let key = (source, entry_ip, arity, product);
    let start = entries.partition_point(|slot| {
        slot.as_ref()
            .is_some_and(|row| (row.source, row.entry_ip, row.arity, row.product()) < key)
    });
    let end = start
        + entries[start..].partition_point(|slot| {
            slot.as_ref()
                .is_some_and(|row| (row.source, row.entry_ip, row.arity, row.product()) <= key)
        });
    start..end
}

enum BindingSlot {
    Free,
    Opening,
    Owned(Arc<SelectedBinding>),
    Retiring,
}
struct GenerationBindingOwner {
    admission: Option<dreamvm_code_server::NativeGenerationAdmissionLease>,
    control_bytes: u64,
    accounting: BuildProductAccounting,
    retirement: Mutex<Option<Arc<ServiceInner>>>,
}
impl GenerationBindingOwner {
    fn arm_retirement(&self, inner: Arc<ServiceInner>) {
        let mut retirement = lock(&self.retirement);
        if let Some(existing) = retirement.as_ref() {
            assert!(
                Arc::ptr_eq(existing, &inner),
                "one owner retires in its service"
            );
            return;
        }
        *retirement = Some(inner);
    }
}
impl Drop for GenerationBindingOwner {
    fn drop(&mut self) {
        drop(self.admission.take());
        self.accounting
            .record_generation_owner_release(self.control_bytes);
        if let Some(inner) = lock(&self.retirement).take() {
            let mut state = lock(&inner.state);
            state.release_binding_metadata(self.control_bytes);
        }
    }
}
struct SelectedBinding {
    artifact: Option<Arc<SelectedArtifactOwner>>,
    #[cfg(feature = "scoped-transaction-jit")]
    transaction_operations: Option<Box<[Option<dreamvm_interp::NativeTransactionOperation>]>>,
    generation: Option<Arc<GenerationBindingOwner>>,
    slot: usize,
    control_bytes: u64,
    accounting: BuildProductAccounting,
    retirement: Mutex<Option<Arc<ServiceInner>>>,
}
impl SelectedBinding {
    fn arm_retirement(&self, inner: Arc<ServiceInner>) {
        let mut retirement = lock(&self.retirement);
        assert!(retirement.is_none(), "an admitted binding retires once");
        *retirement = Some(inner);
    }
}
impl Drop for SelectedBinding {
    fn drop(&mut self) {
        #[cfg(feature = "scoped-transaction-jit")]
        drop(self.transaction_operations.take());
        drop(self.artifact.take());
        // The generation owner must release its metadata before the last view
        // releases the retiring slot and lets service close finish.
        drop(self.generation.take());
        self.accounting
            .record_binding_view_release(self.control_bytes);
        if let Some(inner) = lock(&self.retirement).take() {
            let mut state = lock(&inner.state);
            state.release_binding_slot(self.slot, self.control_bytes);
        }
    }
}
/// Exact service-owned binding retained independently by an activation.
/// This owner grants no machine entry or scheduled execution authority.
pub(crate) struct CodeBindingLease {
    binding: Arc<SelectedBinding>,
}
impl CodeBindingLease {
    #[cfg(feature = "scoped-transaction-jit")]
    fn transaction_parts(
        &self,
    ) -> Option<(
        &dreamvm_native_statepoint::TransactionPlan,
        &crate::execution_word_lowering::transaction_control::TransactionSourceCosts,
        &[Option<dreamvm_interp::NativeTransactionOperation>],
    )> {
        let (plan, costs) = self.binding.artifact.as_ref()?.transaction_packet()?;
        let operations = self.binding.transaction_operations.as_deref()?;
        (operations.len() == plan.sites().len()).then_some((plan, costs, operations))
    }

    /// Join this exact artifact's site table to the reader's callable owner.
    #[cfg(feature = "execution-word-jit")]
    pub(crate) fn scalar_binary_sites_for_reader(
        &self,
        reader: &dreamvm_interp::NativeLocalCallReader<'_, '_, '_>,
    ) -> Option<&[dreamvm_interp::NativeScalarBinarySite]> {
        self.scalar_binary_sites_for_callable(reader.callable())
    }

    fn scalar_binary_sites_for_callable(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
    ) -> Option<&[dreamvm_interp::NativeScalarBinarySite]> {
        if !self.matches_activation(callable) {
            return None;
        }
        self.binding.artifact.as_ref()?.scalar_binary_sites()
    }

    pub(crate) fn matches_activation(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
    ) -> bool {
        self.binding
            .generation
            .as_ref()
            .expect("live binding generation owner")
            .admission
            .as_ref()
            .expect("live generation admission")
            .matches_callable_activation(callable)
    }
}
struct BindingOpen {
    identity: AdmissionIdentity,
    inner: Arc<ServiceInner>,
    artifact: Arc<SelectedArtifactOwner>,
    generation: Option<Arc<GenerationBindingOwner>>,
    slot: usize,
    owner_bytes: u64,
    view_bytes: u64,
    committed: bool,
}
impl Drop for BindingOpen {
    fn drop(&mut self) {
        if !self.committed {
            // An unpublished owner keeps its reservation in this open. An
            // existing owner may be the final reference only after close has
            // extracted and armed its published views.
            drop(self.generation.take());
            let mut state = lock(&self.inner.state);
            if self.owner_bytes != 0 {
                state.release_binding_metadata(self.owner_bytes);
            }
            state.release_binding_slot(self.slot, self.view_bytes);
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the generation-owned packet retains its source plan without an extra allocation"
)]
enum SelectedPacket {
    Integer {
        packet: OwnedIntegerRecursionStatepoints,
        scalar_binary_sites: Vec<dreamvm_interp::NativeScalarBinarySite>,
    },
    #[cfg(feature = "scoped-term-control-jit")]
    Term(dreamvm_native_statepoint::TermControlPlan),
    #[cfg(feature = "scoped-transaction-jit")]
    Transaction {
        plan: dreamvm_native_statepoint::TransactionPlan,
        costs: crate::execution_word_lowering::transaction_control::TransactionSourceCosts,
    },
}
impl SelectedPacket {
    fn retained_heap_bytes(&self) -> Option<u64> {
        match self {
            Self::Integer {
                packet,
                scalar_binary_sites,
            } => {
                let bytes = packet.retained_heap_bytes()?;
                let bytes = {
                    let inline =
                        scalar_binary_sites
                            .capacity()
                            .checked_mul(std::mem::size_of::<
                                dreamvm_interp::NativeScalarBinarySite,
                            >())?;
                    let retained = scalar_binary_sites.iter().try_fold(inline, |total, site| {
                        total.checked_add(site.retained_heap_bytes()?)
                    })?;
                    bytes.checked_add(u64::try_from(retained).ok()?)?
                };
                Some(bytes)
            }
            #[cfg(feature = "scoped-term-control-jit")]
            Self::Term(packet) => packet.retained_heap_bytes(),
            #[cfg(feature = "scoped-transaction-jit")]
            Self::Transaction { plan, costs } => plan
                .retained_heap_bytes()?
                .checked_add(costs.retained_heap_bytes()?),
        }
    }
    fn bind(&self, module: &DreamModule) -> Result<(), SelectedBindingError> {
        match self {
            Self::Integer {
                packet,
                scalar_binary_sites,
            } => {
                if scalar_binary_sites
                    .iter()
                    .any(|site| !site.matches_module(module))
                {
                    return Err(SelectedBindingError::Source);
                }
                for member in packet.execution() {
                    member
                        .bind(module)
                        .map_err(|_| SelectedBindingError::Source)?;
                }
            }
            #[cfg(feature = "scoped-term-control-jit")]
            Self::Term(packet) => {
                packet
                    .execution()
                    .bind(module)
                    .map_err(|_| SelectedBindingError::Source)?;
            }
            #[cfg(feature = "scoped-transaction-jit")]
            Self::Transaction { plan, .. } => {
                plan.execution()
                    .bind(module)
                    .map_err(|_| SelectedBindingError::Source)?;
            }
        }
        Ok(())
    }
}
struct SelectedArtifactOwner {
    text: Option<Arc<TextArtifact>>,
    packet: Option<SelectedPacket>,
    #[cfg(feature = "scoped-transaction-jit")]
    transaction_entry: Option<std::ops::Range<usize>>,
    actual: BuildActual,
    accounting: BuildProductAccounting,
    retirement: Mutex<Option<Arc<ServiceInner>>>,
}
impl SelectedArtifactOwner {
    #[cfg(feature = "scoped-transaction-jit")]
    fn transaction_entry(
        &self,
    ) -> Option<crate::safe_artifact_loader::QualifiedTransactionEntry<'_>> {
        self.text
            .as_ref()?
            .transaction_entry(self.transaction_entry.clone()?)
    }
    fn integer_packet(&self) -> Option<&OwnedIntegerRecursionStatepoints> {
        match self.packet.as_ref()? {
            SelectedPacket::Integer { packet, .. } => Some(packet),
            #[cfg(feature = "scoped-term-control-jit")]
            SelectedPacket::Term(_) => None,
            #[cfg(feature = "scoped-transaction-jit")]
            SelectedPacket::Transaction { .. } => None,
        }
    }
    fn scalar_binary_sites(&self) -> Option<&[dreamvm_interp::NativeScalarBinarySite]> {
        match self.packet.as_ref()? {
            SelectedPacket::Integer {
                scalar_binary_sites,
                ..
            } => Some(scalar_binary_sites),
            #[cfg(feature = "scoped-term-control-jit")]
            SelectedPacket::Term(_) => None,
            #[cfg(feature = "scoped-transaction-jit")]
            SelectedPacket::Transaction { .. } => None,
        }
    }
    #[cfg(feature = "scoped-term-control-jit")]
    fn term_packet(&self) -> Option<&dreamvm_native_statepoint::TermControlPlan> {
        match self.packet.as_ref()? {
            SelectedPacket::Term(packet) => Some(packet),
            SelectedPacket::Integer { .. } => None,
            #[cfg(feature = "scoped-transaction-jit")]
            SelectedPacket::Transaction { .. } => None,
        }
    }
    #[cfg(feature = "scoped-transaction-jit")]
    fn transaction_packet(
        &self,
    ) -> Option<(
        &dreamvm_native_statepoint::TransactionPlan,
        &crate::execution_word_lowering::transaction_control::TransactionSourceCosts,
    )> {
        match self.packet.as_ref()? {
            SelectedPacket::Transaction { plan, costs } => Some((plan, costs)),
            _ => None,
        }
    }
    fn arm_retirement(&self, inner: Arc<ServiceInner>) {
        let mut retirement = lock(&self.retirement);
        assert!(retirement.is_none(), "an admitted artifact retires once");
        *retirement = Some(inner);
    }
}
impl Drop for SelectedArtifactOwner {
    fn drop(&mut self) {
        drop(self.packet.take());
        drop(self.text.take());
        self.accounting.record_release(self.actual);
        if let Some(inner) = lock(&self.retirement).take() {
            lock(&inner.state).release_retiring_product(self.actual.retained);
        }
    }
}

enum StoredArtifact {
    Production(Arc<SelectedArtifactOwner>),
    #[cfg(test)]
    Test(TestArtifact),
}

impl fmt::Debug for StoredArtifact {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Production(owner) => formatter
                .debug_struct("StoredArtifact::Production")
                .field(
                    "artifact",
                    &text_artifact_digest(owner.text.as_ref().expect("live artifact")),
                )
                .field(
                    "statepoint_members",
                    &owner
                        .integer_packet()
                        .map_or(1, |packet| packet.execution().len()),
                )
                .finish(),
            #[cfg(test)]
            Self::Test(_) => formatter.write_str("StoredArtifact::Test(..)"),
        }
    }
}

struct StoreState {
    lifecycle: ServiceLifecycle,
    limits: VmNativeTextLimits,
    next_attempt: u64,
    entries: Vec<Option<Entry>>,
    free_entry_slots: Vec<usize>,
    outcomes: Vec<Option<BuildOutcome>>,
    free_outcome_slots: Vec<usize>,
    source_index: HashMap<AdmissionIdentity, usize>,
    artifact_index: HashMap<ArtifactKeyDigest, usize>,
    #[cfg(any(
        feature = "scoped-term-control-jit",
        feature = "scoped-transaction-jit"
    ))]
    occupied_term_entries: usize,
    initial_source_index_capacity: usize,
    initial_artifact_index_capacity: usize,
    live_permits: usize,
    retiring_products: usize,
    retiring_bindings: usize,
    bindings: Box<[BindingSlot]>,
    binding_directory_bytes: u64,
    #[cfg(feature = "execution-word-jit")]
    cold_entries: Box<[Option<ColdEntryObservation>]>,
    #[cfg(feature = "execution-word-jit")]
    cold_prune_cursor: usize,
    #[cfg(feature = "execution-word-jit")]
    cold_directory_bytes: u64,
    reservation: VmNativeTextReservation,
    counters: NativeCodeServiceCounters,
    physical: StorePhysicalAccounting,
}

impl StoreState {
    fn new(limits: VmNativeTextLimits, physical: StorePhysicalAccounting) -> Self {
        let entry_limit = limits.capacity().max_entries().get();
        let outcome_limit = limits.capacity().max_terminal_outcomes().get();
        let mut entries = Vec::with_capacity(entry_limit);
        entries.resize_with(entry_limit, || None);
        let mut free_entry_slots = Vec::with_capacity(entry_limit);
        free_entry_slots.extend((0..entry_limit).rev());
        let mut outcomes = Vec::with_capacity(outcome_limit);
        outcomes.resize_with(outcome_limit, || None);
        let mut free_outcome_slots = Vec::with_capacity(outcome_limit);
        free_outcome_slots.extend((0..outcome_limit).rev());
        let source_index = HashMap::with_capacity(entry_limit);
        let artifact_index = HashMap::with_capacity(entry_limit);
        let initial_source_index_capacity = source_index.capacity();
        let initial_artifact_index_capacity = artifact_index.capacity();
        assert!(
            initial_source_index_capacity >= entry_limit,
            "source index reserves the complete entry ceiling"
        );
        assert!(
            initial_artifact_index_capacity >= entry_limit,
            "artifact index reserves the complete entry ceiling"
        );
        let entry_bytes = allocation_bytes::<Option<Entry>>(entries.capacity());
        let outcome_bytes = allocation_bytes::<Option<BuildOutcome>>(outcomes.capacity());
        physical.record_creation(StoreBoundedAllocationShape {
            entry_slot_payload_bytes: entry_bytes,
            outcome_slot_payload_bytes: outcome_bytes,
            entry_slot_capacity: entries.capacity(),
            outcome_slot_capacity: outcomes.capacity(),
            free_entry_slot_capacity: free_entry_slots.capacity(),
            free_outcome_slot_capacity: free_outcome_slots.capacity(),
            source_index_capacity: initial_source_index_capacity,
            artifact_index_capacity: initial_artifact_index_capacity,
        });
        Self {
            lifecycle: ServiceLifecycle::Open,
            limits,
            next_attempt: 1,
            entries,
            free_entry_slots,
            outcomes,
            free_outcome_slots,
            source_index,
            artifact_index,
            #[cfg(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            ))]
            occupied_term_entries: 0,
            initial_source_index_capacity,
            initial_artifact_index_capacity,
            live_permits: 0,
            retiring_products: 0,
            retiring_bindings: 0,
            bindings: Box::new([]),
            binding_directory_bytes: 0,
            #[cfg(feature = "execution-word-jit")]
            cold_entries: Box::new([]),
            #[cfg(feature = "execution-word-jit")]
            cold_prune_cursor: 0,
            #[cfg(feature = "execution-word-jit")]
            cold_directory_bytes: 0,
            reservation: VmNativeTextReservation::empty(),
            counters: NativeCodeServiceCounters::default(),
            physical,
        }
    }

    fn find_integer_head(
        &self,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
    ) -> Option<usize> {
        self.find_identity(AdmissionIdentity::integer_head(source, entry_ip, arity))
    }

    fn find_entry(&self, source: RawBeamSha256) -> Option<usize> {
        self.find_identity(AdmissionIdentity::integer(source))
    }

    fn find_identity(&self, identity: AdmissionIdentity) -> Option<usize> {
        self.source_index.get(&identity).copied()
    }

    #[cfg(feature = "execution-word-jit")]
    fn reclaim_expired_cold_entries(&mut self) -> usize {
        let occupied = self.cold_entries.partition_point(|slot| slot.is_some());
        if occupied == 0 {
            self.cold_prune_cursor = 0;
            return 0;
        }

        let start = self.cold_prune_cursor.min(occupied - 1);
        let end = start.saturating_add(COLD_ENTRY_RECLAIM_BATCH).min(occupied);
        let found_expired = self.cold_entries[start..end]
            .iter()
            .flatten()
            .any(|row| !row.generation.is_alive());
        if !found_expired {
            self.cold_prune_cursor = if end == occupied { 0 } else { end };
            return occupied;
        }

        // Live misses check only a fixed slice. Once that slice proves expiry,
        // one stable pass removes all currently dead rows and restores the
        // sorted occupied prefix. This full compaction is paid only when an
        // expired weak generation was actually found.
        let mut live = 0;
        for index in 0..occupied {
            let Some(row) = self.cold_entries[index].take() else {
                unreachable!("cold observations occupy a sorted prefix");
            };
            if row.generation.is_alive() {
                self.cold_entries[live] = Some(row);
                live += 1;
            }
        }
        for slot in self.cold_entries.iter_mut().take(occupied).skip(live) {
            *slot = None;
        }
        self.cold_prune_cursor = 0;
        live
    }

    #[cfg(feature = "execution-word-jit")]
    fn prepare_cold_entry_slot(&mut self) -> Option<usize> {
        // Use the same bounded rotating slice for expiry and positive rows, so
        // misses cannot repeatedly scan a full live boot directory.
        let occupied = self.cold_entries.partition_point(|slot| slot.is_some());
        let start = self.cold_prune_cursor.min(occupied.saturating_sub(1));
        let live = self.reclaim_expired_cold_entries();
        if live < self.cold_entries.len() {
            return Some(live);
        }
        let end = start.saturating_add(COLD_ENTRY_RECLAIM_BATCH).min(live);
        let index = (start..end).find(|&index| {
            let row = self.cold_entries[index]
                .as_ref()
                .expect("occupied cold prefix");
            row.product()
                == crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT
                && matches!(row.policy, ColdEntryPolicy::InterpreterOnly)
                && self
                    .find_integer_head(row.source, row.entry_ip, row.arity)
                    .or_else(|| self.find_entry(row.source))
                    .is_some_and(|slot| matches!(self.entry(slot).state, EntryState::Owned { .. }))
        })?;
        // Readiness remains in the owned artifact directory. Never evict
        // source or head refusals, whose sibling-head queries still need them.
        self.cold_entries[index..live].rotate_left(1);
        self.cold_entries[live - 1] = None;
        Some(live - 1)
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn find_term_head(&self, source: RawBeamSha256, entry_ip: usize, arity: u32) -> Option<usize> {
        #[cfg(test)]
        TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS
            .set(TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS.get().saturating_add(1));
        self.find_product_head(
            source,
            entry_ip,
            arity,
            dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30,
        )
    }

    #[cfg(any(
        feature = "scoped-term-control-jit",
        feature = "scoped-transaction-jit"
    ))]
    fn find_product_head(
        &self,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
        product: dreamvm_native_code::NativeExecutionProduct,
    ) -> Option<usize> {
        if self.occupied_term_entries == 0 {
            return None;
        }
        self.entries.iter().position(|slot| {
            slot.as_ref().is_some_and(|entry| {
                entry.identity.source == source
                    && entry.identity.product == Some(product)
                    && entry.identity.canonical.is_some()
                    && entry.identity.term_head == Some((entry_ip, arity))
            })
        })
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn term_entry_ready(
        &self,
        index: usize,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let entry = self.entry(index);
        if entry.identity.source != source || entry.identity.term_head != Some((entry_ip, arity)) {
            return false;
        }
        let EntryState::Owned { product, .. } = &entry.state else {
            return false;
        };
        let Some(StoredArtifact::Production(artifact)) = &product.artifact else {
            return false;
        };
        let (Some(packet), Some(text)) = (artifact.term_packet(), artifact.text.as_ref()) else {
            return false;
        };
        let Some(head) = module.function_at_ip(entry_ip) else {
            return false;
        };
        if head.arity != arity
            || module.label_offsets.get(&head.entry) != Some(&entry_ip)
            || packet.execution().source.entry != head.entry
        {
            return false;
        }
        text.term_entry_bytes(dreamvm_native_code::NativeFunctionIdentity::new(
            head.entry.0,
            dreamvm_native_code::NativeFunctionRole::ScopedTermControlEntry,
        ))
        .is_some()
    }

    fn find_attempt(&self, source: RawBeamSha256, attempt: BuildAttempt) -> Option<usize> {
        self.entries.iter().position(|slot| {
            slot.as_ref()
                .is_some_and(|entry| entry.identity.source == source && entry.attempt == attempt)
        })
    }

    fn entry(&self, slot: usize) -> &Entry {
        self.entries[slot]
            .as_ref()
            .expect("indexed entry slot remains populated")
    }

    fn entry_mut(&mut self, slot: usize) -> &mut Entry {
        self.entries[slot]
            .as_mut()
            .expect("indexed entry slot remains populated")
    }

    fn take_entry(&mut self, slot: usize) -> Entry {
        let entry = self.entries[slot]
            .take()
            .expect("indexed entry slot remains populated");
        #[cfg(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        ))]
        if entry.identity.term_head.is_some() {
            self.occupied_term_entries = self
                .occupied_term_entries
                .checked_sub(1)
                .expect("one admitted term entry is being removed");
        }
        assert_eq!(
            self.source_index.remove(&entry.identity),
            Some(slot),
            "source index points to the exact occupied slot"
        );
        if let EntryState::Owned { artifact_key, .. } = &entry.state {
            assert_eq!(
                self.artifact_index.remove(artifact_key),
                Some(slot),
                "artifact index points to the exact owned slot"
            );
        }
        self.free_entry_slots.push(slot);
        entry
    }

    fn assert_index_capacities(&self) {
        assert_eq!(
            self.source_index.capacity(),
            self.initial_source_index_capacity,
            "bounded source index must never reallocate"
        );
        assert_eq!(
            self.artifact_index.capacity(),
            self.initial_artifact_index_capacity,
            "bounded artifact index must never reallocate"
        );
    }

    fn acquire_permit(&mut self) {
        self.live_permits = self
            .live_permits
            .checked_add(1)
            .expect("permit population is bounded by admitted attempts");
    }

    fn release_permit(&mut self) {
        assert!(self.live_permits > 0, "one live permit is being released");
        self.live_permits -= 1;
        self.finish_close();
    }

    fn reserve_waiter(&mut self, outcome_slot: usize) -> Result<(), VmNativeTextReservationError> {
        let outcome = self.outcomes[outcome_slot]
            .as_ref()
            .expect("building entry owns its fixed outcome slot");
        let resulting = std::num::NonZeroUsize::new(outcome.joiners.saturating_add(1))
            .expect("one joined waiter is nonzero");
        let next = self.reservation.reserve_joiner(self.limits, resulting)?;
        self.reservation = next;
        self.outcomes[outcome_slot]
            .as_mut()
            .expect("building entry owns its fixed outcome slot")
            .joiners = resulting.get();
        increment_counter!(self.counters, build_joiners);
        increment_counter!(self.counters, duplicate_builds_avoided);
        increment_counter!(self.counters, waiter_reservations_acquired);
        Ok(())
    }

    fn reserve_new_build(
        &mut self,
        identity: AdmissionIdentity,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> Result<(BuildAttempt, usize), NativeTextTerminal> {
        let Some(&outcome_slot) = self.free_outcome_slots.last() else {
            return Err(NativeTextTerminal::Capacity(
                VmNativeTextBudgetDimension::TerminalOutcomes,
            ));
        };
        let Some(&entry_slot) = self.free_entry_slots.last() else {
            return Err(NativeTextTerminal::Capacity(
                VmNativeTextBudgetDimension::Entries,
            ));
        };
        let next = self
            .reservation
            .reserve_prebuild(self.limits, declaration, 1)
            .and_then(|reserved| reserved.reserve_terminal_outcome(self.limits))
            .map_err(reservation_terminal)?;
        let attempt = BuildAttempt(self.next_attempt);
        let next_attempt = self
            .next_attempt
            .checked_add(1)
            .ok_or(NativeTextTerminal::AttemptExhausted)?;
        self.next_attempt = next_attempt;
        assert_eq!(self.free_outcome_slots.pop(), Some(outcome_slot));
        assert_eq!(self.free_entry_slots.pop(), Some(entry_slot));
        self.outcomes[outcome_slot] = Some(BuildOutcome {
            attempt,
            joiners: 1,
            receipt: Arc::new(OutcomeReceipt::pending()),
        });
        self.entries[entry_slot] = Some(Entry {
            identity,
            attempt,
            state: EntryState::Building {
                declaration,
                outcome_slot,
            },
        });
        #[cfg(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        ))]
        if identity.term_head.is_some() {
            self.occupied_term_entries = self
                .occupied_term_entries
                .checked_add(1)
                .expect("admitted term entries are bounded by the entry ceiling");
        }
        assert_eq!(
            self.source_index.insert(identity, entry_slot),
            None,
            "one provisional source owns one store entry"
        );
        self.assert_index_capacities();
        self.reservation = next;
        increment_counter!(self.counters, misses);
        increment_counter!(self.counters, builders_admitted);
        increment_counter!(self.counters, outcome_slots_acquired);
        increment_counter!(self.counters, waiter_reservations_acquired);
        Ok((attempt, outcome_slot))
    }

    fn resolve_outcome(
        &mut self,
        outcome_slot: usize,
        attempt: BuildAttempt,
        terminal: NativeTextTerminal,
    ) {
        let outcome = self.outcomes[outcome_slot]
            .as_ref()
            .expect("admitted build retains its fixed outcome slot");
        assert_eq!(outcome.attempt, attempt, "outcome attempt remains exact");
        outcome.receipt.resolve(terminal);
        let clear = outcome.joiners == 0;
        if clear {
            self.clear_outcome(outcome_slot);
        }
    }

    fn clear_outcome(&mut self, outcome_slot: usize) {
        let outcome = self.outcomes[outcome_slot]
            .take()
            .expect("fixed outcome slot is populated before release");
        assert_eq!(outcome.joiners, 0, "live waiters retain their outcome");
        assert!(
            outcome.receipt.is_resolved(),
            "pending outcomes are not released"
        );
        self.free_outcome_slots.push(outcome_slot);
        self.reservation = self
            .reservation
            .release_terminal_outcome()
            .expect("a populated outcome owns one reservation");
        increment_counter!(self.counters, outcome_slots_released);
        self.finish_close();
    }

    fn release_waiter(&mut self, outcome_slot: usize, attempt: BuildAttempt) {
        let clear = {
            let Some(outcome) = self.outcomes[outcome_slot].as_mut() else {
                return;
            };
            if outcome.attempt != attempt {
                return;
            }
            assert!(outcome.joiners > 0, "live waiter owns one reservation");
            outcome.joiners -= 1;
            outcome.joiners == 0 && outcome.receipt.is_resolved()
        };
        self.reservation = self
            .reservation
            .release_joiner()
            .expect("live waiter owns one aggregate reservation");
        increment_counter!(self.counters, waiter_reservations_released);
        if clear {
            self.clear_outcome(outcome_slot);
        }
    }

    fn complete(
        &mut self,
        source: RawBeamSha256,
        attempt: BuildAttempt,
        product: BuildProduct,
    ) -> Result<(), NativeTextTerminal> {
        let Some(index) = self.find_attempt(source, attempt) else {
            return Err(NativeTextTerminal::StoreClosed);
        };
        if self.entry(index).attempt != attempt {
            return Err(NativeTextTerminal::Abandoned);
        }
        if product.source != source {
            return Err(NativeTextTerminal::InvalidSourceIdentity);
        }
        #[cfg(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        ))]
        if self
            .entry(index)
            .identity
            .canonical
            .is_some_and(|key| key != product.artifact_key)
        {
            return Err(NativeTextTerminal::BackendRejected);
        }
        let (declaration, outcome_slot) = match &self.entry(index).state {
            EntryState::Building {
                declaration,
                outcome_slot,
            } => (*declaration, *outcome_slot),
            EntryState::Owned { .. } => {
                return Err(NativeTextTerminal::Abandoned);
            }
        };
        if !actual_fits(declaration, product.actual) {
            return Err(NativeTextTerminal::ActualExceedsDeclaration);
        }
        if self.artifact_index.contains_key(&product.artifact_key) {
            return Err(NativeTextTerminal::BackendRejected);
        }
        let next = match self
            .reservation
            .retain_completed_prebuild(declaration, product.actual.retained)
        {
            Ok(next) => next,
            Err(_) => {
                return Err(NativeTextTerminal::ActualExceedsDeclaration);
            }
        };
        self.reservation = next;
        let artifact_key = product.artifact_key;
        self.entry_mut(index).state = EntryState::Owned {
            artifact_key,
            product,
        };
        assert_eq!(self.artifact_index.insert(artifact_key, index), None);
        self.assert_index_capacities();
        self.resolve_outcome(outcome_slot, attempt, NativeTextTerminal::Owned);
        increment_counter!(self.counters, build_successes);
        Ok(())
    }

    fn reject(
        &mut self,
        source: RawBeamSha256,
        attempt: BuildAttempt,
        terminal: NativeTextTerminal,
    ) -> bool {
        let Some(index) = self.find_attempt(source, attempt) else {
            return false;
        };
        if self.entry(index).attempt != attempt {
            return false;
        }
        let (declaration, outcome_slot) = match &self.entry(index).state {
            EntryState::Building {
                declaration,
                outcome_slot,
            } => (*declaration, *outcome_slot),
            EntryState::Owned { .. } => return false,
        };
        self.take_entry(index);
        self.reservation = self
            .reservation
            .terminalize_prebuild(declaration)
            .expect("building entry owns its complete pre-build reservation");
        self.resolve_outcome(outcome_slot, attempt, terminal);
        increment_counter!(self.counters, build_rejections);
        match terminal {
            NativeTextTerminal::WorkerPanicked => increment_counter!(self.counters, worker_panics),
            NativeTextTerminal::Abandoned => increment_counter!(self.counters, abandoned_builds),
            NativeTextTerminal::StoreClosed => increment_counter!(self.counters, close_terminals),
            NativeTextTerminal::WorkerUnavailable => {
                increment_counter!(self.counters, worker_refusals);
            }
            _ => {}
        }
        self.finish_close();
        true
    }

    fn begin_close(&mut self) -> Vec<BuildProduct> {
        if self.lifecycle != ServiceLifecycle::Open {
            return Vec::new();
        }
        self.lifecycle = ServiceLifecycle::Closing;
        let mut products = Vec::new();
        for slot in 0..self.entries.len() {
            if self.entries[slot].is_none() {
                continue;
            }
            let entry = self.take_entry(slot);
            match entry.state {
                EntryState::Building {
                    declaration,
                    outcome_slot,
                } => {
                    self.reservation = self
                        .reservation
                        .terminalize_prebuild(declaration)
                        .expect("building entry owns its complete reservation");
                    self.resolve_outcome(
                        outcome_slot,
                        entry.attempt,
                        NativeTextTerminal::StoreClosed,
                    );
                    increment_counter!(self.counters, build_rejections);
                    increment_counter!(self.counters, close_terminals);
                }
                EntryState::Owned { product, .. } => {
                    self.retiring_products = self
                        .retiring_products
                        .checked_add(1)
                        .expect("retiring count is bounded by entry capacity");
                    products.push(product);
                }
            }
        }
        // Receipts are caller-owned inert terminal values after close. They
        // retain no service authority, so release every waiter and outcome
        // reservation now rather than making VM lifetime depend on receipt
        // drop. Already-terminal receipts preserve their original terminal.
        for outcome_slot in 0..self.outcomes.len() {
            let Some(outcome) = self.outcomes[outcome_slot].as_ref() else {
                continue;
            };
            assert!(
                outcome.receipt.is_resolved(),
                "close resolves every outcome before detaching receipts"
            );
            let joiners = outcome.joiners;
            self.outcomes[outcome_slot]
                .as_mut()
                .expect("close retains the outcome until detachment")
                .joiners = 0;
            self.reservation = self
                .reservation
                .release_joiners(joiners)
                .expect("detached receipts own the recorded waiter reservations");
            add_counter(
                &mut self.counters.waiter_reservations_released,
                &mut self.counters.saturated,
                u64::try_from(joiners).unwrap_or(u64::MAX),
            );
            self.clear_outcome(outcome_slot);
        }
        self.finish_close();
        products
    }

    /// Move every binding whose callable generation has ended out of the
    /// directory. The caller retires the returned views outside the lock.
    fn take_expired_bindings(&mut self) -> Vec<Arc<SelectedBinding>> {
        let mut expired = Vec::new();
        for slot in &mut self.bindings {
            let BindingSlot::Owned(binding) = slot else {
                continue;
            };
            let alive = binding
                .generation
                .as_ref()
                .and_then(|owner| owner.admission.as_ref())
                .is_none_or(dreamvm_code_server::NativeGenerationAdmissionLease::callable_is_alive);
            if alive {
                continue;
            }
            let BindingSlot::Owned(binding) = std::mem::replace(slot, BindingSlot::Retiring) else {
                unreachable!("the slot was just observed owned");
            };
            self.retiring_bindings += 1;
            expired.push(binding);
        }
        expired
    }

    fn release_binding_slot(&mut self, slot: usize, bytes: u64) {
        let previous = std::mem::replace(&mut self.bindings[slot], BindingSlot::Free);
        match previous {
            BindingSlot::Opening => {}
            BindingSlot::Retiring => {
                assert!(self.retiring_bindings > 0, "retiring binding owns a count");
                self.retiring_bindings -= 1;
            }
            _ => panic!("only an open or extracted binding releases its slot"),
        }
        self.release_binding_metadata(bytes);
    }

    fn release_binding_metadata(&mut self, bytes: u64) {
        self.reservation = self
            .reservation
            .release_binding_metadata(bytes)
            .expect("binding control retains its exact payload reservation");
        self.finish_close();
    }

    fn release_retiring_product(&mut self, actual: VmNativeTextRetainedActual) {
        assert!(self.retiring_products > 0, "retiring product is accounted");
        self.retiring_products -= 1;
        self.reservation = self
            .reservation
            .release_retained(actual)
            .expect("retiring artifact retains its exact reservation through drop");
        self.finish_close();
    }

    fn finish_close(&mut self) {
        #[cfg(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        ))]
        let term_entries_drained = self.occupied_term_entries == 0;
        #[cfg(not(any(
            feature = "scoped-term-control-jit",
            feature = "scoped-transaction-jit"
        )))]
        let term_entries_drained = true;
        if self.lifecycle == ServiceLifecycle::Closing
            && self.source_index.is_empty()
            && self.artifact_index.is_empty()
            && term_entries_drained
            && self.live_permits == 0
            && self.retiring_products == 0
            && self.retiring_bindings == 0
            && self.outcomes.iter().all(Option::is_none)
        {
            if self.binding_directory_bytes != 0 {
                let bytes = self.binding_directory_bytes;
                self.bindings = Box::new([]);
                self.binding_directory_bytes = 0;
                self.reservation = self
                    .reservation
                    .release_binding_metadata(bytes)
                    .expect("fixed directory retains exact requested payload");
                self.physical.record_binding_directory_release(bytes);
            }
            #[cfg(feature = "execution-word-jit")]
            if self.cold_directory_bytes != 0 {
                let bytes = self.cold_directory_bytes;
                self.cold_entries = Box::new([]);
                self.cold_prune_cursor = 0;
                self.cold_directory_bytes = 0;
                self.reservation = self
                    .reservation
                    .release_binding_metadata(bytes)
                    .expect("fixed cold observations retain exact requested payload");
                self.physical.record_cold_directory_release(bytes);
            }
            self.lifecycle = ServiceLifecycle::Closed;
        }
    }
}

impl Drop for StoreState {
    fn drop(&mut self) {
        self.physical.record_state_release();
    }
}

struct ServiceInner {
    plan: Arc<VmNativeTextPlan>,
    accounting: ArtifactAccountingScope,
    product_accounting: BuildProductAccounting,
    #[cfg(feature = "execution-word-jit")]
    owned_source_filter: [std::sync::atomic::AtomicU64; 32],
    state: Mutex<StoreState>,
}

impl ServiceInner {
    #[cfg(feature = "execution-word-jit")]
    #[inline]
    fn source_filter_coords(source: RawBeamSha256) -> (usize, u64) {
        let bytes = source.as_bytes();
        let word = (u16::from_le_bytes([bytes[0], bytes[1]]) as usize) & 31;
        let bit = 1u64 << (bytes[2] & 63);
        (word, bit)
    }

    #[inline]
    fn note_owned_source(&self, source: RawBeamSha256) {
        #[cfg(feature = "execution-word-jit")]
        {
            let (word, bit) = Self::source_filter_coords(source);
            self.owned_source_filter[word].fetch_or(bit, std::sync::atomic::Ordering::Release);
        }
        #[cfg(not(feature = "execution-word-jit"))]
        {
            let _ = source;
        }
    }

    #[cfg(feature = "execution-word-jit")]
    #[inline]
    fn source_may_be_owned(&self, source: RawBeamSha256) -> bool {
        let (word, bit) = Self::source_filter_coords(source);
        (self.owned_source_filter[word].load(std::sync::atomic::Ordering::Acquire) & bit) != 0
    }
    // Join only rows whose canonical selected producer was already admitted.
    // The caller retains the same store lock through lookup and reservation.
    fn join_existing_locked(
        self: &Arc<Self>,
        state: &mut StoreState,
        source: RawBeamSha256,
    ) -> Option<NativeTextRequest> {
        self.join_identity_locked(state, AdmissionIdentity::integer(source))
    }

    fn join_identity_locked(
        self: &Arc<Self>,
        state: &mut StoreState,
        identity: AdmissionIdentity,
    ) -> Option<NativeTextRequest> {
        if let Some(index) = state.find_identity(identity) {
            let attempt = state.entry(index).attempt;
            match &state.entry(index).state {
                EntryState::Owned { .. } => {
                    increment_counter!(state.counters, owned_hits);
                    return Some(NativeTextRequest::Owned);
                }
                EntryState::Building { outcome_slot, .. } => {
                    let outcome_slot = *outcome_slot;
                    if let Err(error) = state.reserve_waiter(outcome_slot) {
                        increment_counter!(state.counters, capacity_refusals);
                        return Some(NativeTextRequest::Bypass(reservation_terminal(error)));
                    }
                    let receipt = Arc::clone(
                        &state.outcomes[outcome_slot]
                            .as_ref()
                            .expect("building entry owns its outcome")
                            .receipt,
                    );
                    return Some(NativeTextRequest::Pending(BuildWaiter {
                        inner: Arc::downgrade(self),
                        receipt,
                        outcome_slot,
                        attempt,
                        builder: false,
                        released: false,
                    }));
                }
            }
        }
        None
    }

    fn admit(
        self: &Arc<Self>,
        source: RawBeamSha256,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> NativeTextRequest {
        self.admit_identity(AdmissionIdentity::integer(source), declaration)
    }

    fn admit_identity(
        self: &Arc<Self>,
        identity: AdmissionIdentity,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> NativeTextRequest {
        let mut state = lock(&self.state);
        increment_counter!(state.counters, requests);
        if let Some(request) = self.join_identity_locked(&mut state, identity) {
            return request;
        }
        if state.lifecycle != ServiceLifecycle::Open {
            increment_counter!(state.counters, closed_refusals);
            return NativeTextRequest::Bypass(NativeTextTerminal::StoreClosed);
        }
        let (attempt, outcome_slot) = match state.reserve_new_build(identity, declaration) {
            Ok(admitted) => admitted,
            Err(terminal) => {
                increment_counter!(state.counters, capacity_refusals);
                return NativeTextRequest::Bypass(terminal);
            }
        };
        let receipt = Arc::clone(
            &state.outcomes[outcome_slot]
                .as_ref()
                .expect("new build owns its outcome")
                .receipt,
        );
        NativeTextRequest::Pending(BuildWaiter {
            inner: Arc::downgrade(self),
            receipt,
            outcome_slot,
            attempt,
            builder: true,
            released: false,
        })
    }

    fn permit(self: &Arc<Self>, source: RawBeamSha256) -> Option<BuildPermit> {
        self.permit_identity(AdmissionIdentity::integer(source))
    }

    fn permit_identity(self: &Arc<Self>, identity: AdmissionIdentity) -> Option<BuildPermit> {
        let source = identity.source;
        let mut state = lock(&self.state);
        let entry = state.entry(state.find_identity(identity)?);
        if !matches!(&entry.state, EntryState::Building { .. }) {
            return None;
        }
        let attempt = entry.attempt;
        state.acquire_permit();
        Some(BuildPermit {
            inner: Arc::downgrade(self),
            source,
            attempt,
            resolved: false,
            released: false,
        })
    }

    fn reject_invalid_source(&self) -> NativeTextRequest {
        let mut state = lock(&self.state);
        increment_counter!(state.counters, requests);
        increment_counter!(state.counters, invalid_source_refusals);
        NativeTextRequest::Bypass(NativeTextTerminal::InvalidSourceIdentity)
    }

    /// Arm an extracted directory view to release its slot and metadata when
    /// the last holder drops it. An activation still holding the view keeps it
    /// alive until it finishes.
    fn retire_binding(self: &Arc<Self>, binding: Arc<SelectedBinding>) {
        binding
            .generation
            .as_ref()
            .expect("admitted view retains its generation owner")
            .arm_retirement(Arc::clone(self));
        binding.arm_retirement(Arc::clone(self));
        drop(binding);
    }

    fn close(self: &Arc<Self>) {
        let (bindings, products) = {
            let mut state = lock(&self.state);
            let mut bindings = Vec::new();
            for index in 0..state.bindings.len() {
                let slot = std::mem::replace(&mut state.bindings[index], BindingSlot::Free);
                match slot {
                    BindingSlot::Owned(binding) => {
                        state.bindings[index] = BindingSlot::Retiring;
                        state.retiring_bindings += 1;
                        bindings.push(binding);
                    }
                    BindingSlot::Opening => {
                        state.bindings[index] = BindingSlot::Retiring;
                        state.retiring_bindings += 1;
                    }
                    other => state.bindings[index] = other,
                }
            }
            (bindings, state.begin_close())
        };
        for binding in bindings {
            self.retire_binding(binding);
        }
        for product in products {
            if let Some(StoredArtifact::Production(owner)) = &product.artifact {
                owner.arm_retirement(Arc::clone(self));
                drop(product);
            } else {
                let actual = product.actual.retained;
                drop(product);
                lock(&self.state).release_retiring_product(actual);
            }
        }
    }
}

struct BuildWaiter {
    inner: Weak<ServiceInner>,
    receipt: Arc<OutcomeReceipt>,
    outcome_slot: usize,
    attempt: BuildAttempt,
    builder: bool,
    released: bool,
}

impl BuildWaiter {
    fn resolution(&self) -> WaitResolution {
        self.receipt.resolution()
    }
}

impl Drop for BuildWaiter {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner.state).release_waiter(self.outcome_slot, self.attempt);
        }
    }
}

struct BuildPermit {
    inner: Weak<ServiceInner>,
    source: RawBeamSha256,
    attempt: BuildAttempt,
    resolved: bool,
    released: bool,
}

impl BuildPermit {
    fn is_active(&self) -> bool {
        let Some(inner) = self.inner.upgrade() else {
            return false;
        };
        let state = lock(&inner.state);
        let Some(slot) = state.find_attempt(self.source, self.attempt) else {
            return false;
        };
        let entry = state.entry(slot);
        entry.attempt == self.attempt && matches!(&entry.state, EntryState::Building { .. })
    }

    fn reject(&mut self, terminal: NativeTextTerminal) {
        if self.resolved {
            return;
        }
        self.resolved = true;
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner.state).reject(self.source, self.attempt, terminal);
        }
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner.state).release_permit();
        }
    }
}

impl Drop for BuildPermit {
    fn drop(&mut self) {
        if !self.resolved {
            self.reject(if thread::panicking() {
                NativeTextTerminal::WorkerPanicked
            } else {
                NativeTextTerminal::Abandoned
            });
        }
        self.release();
    }
}

#[derive(Clone, Copy)]
struct BuildActual {
    retained: VmNativeTextRetainedActual,
    object_bytes: u64,
    transient_build_bytes: u64,
}

struct BuildProduct {
    source: RawBeamSha256,
    artifact_key: ArtifactKeyDigest,
    artifact: Option<StoredArtifact>,
    actual: BuildActual,
    accounting: BuildProductAccounting,
}

impl BuildProduct {
    fn new(
        source: RawBeamSha256,
        artifact_key: ArtifactKeyDigest,
        artifact: StoredArtifact,
        actual: BuildActual,
        accounting: BuildProductAccounting,
    ) -> Self {
        if !matches!(&artifact, StoredArtifact::Production(_)) {
            accounting.record_creation(actual);
        }
        Self {
            source,
            artifact_key,
            artifact: Some(artifact),
            actual,
            accounting,
        }
    }
}

impl Drop for BuildProduct {
    fn drop(&mut self) {
        // Release the physical artifact first. The P3 retained-product ledger
        // remains live until map ownership has run its P2 terminal path.
        let shared = matches!(&self.artifact, Some(StoredArtifact::Production(_)));
        drop(self.artifact.take());
        if !shared {
            self.accounting.record_release(self.actual);
        }
    }
}

struct FinalInsertGuard {
    permit: Option<BuildPermit>,
    product: Option<BuildProduct>,
}

impl FinalInsertGuard {
    fn new(permit: BuildPermit, product: BuildProduct) -> Self {
        Self {
            permit: Some(permit),
            product: Some(product),
        }
    }

    fn insert(mut self) -> Result<(), NativeTextTerminal> {
        let mut permit = self.permit.take().expect("final insert owns its permit");
        let product = self.product.take().expect("final insert owns its artifact");
        let Some(inner) = permit.inner.upgrade() else {
            drop(product);
            permit.resolved = true;
            return Err(NativeTextTerminal::Abandoned);
        };
        let completion = {
            let mut state = lock(&inner.state);
            let result = state.complete(permit.source, permit.attempt, product);
            if result.is_ok() {
                inner.note_owned_source(permit.source);
            }
            result
        };
        match completion {
            Ok(()) => {
                permit.resolved = true;
                Ok(())
            }
            Err(terminal) => {
                // `complete` drops the rejected physical artifact while the
                // state lock still protects its conservative reservation.
                permit.reject(terminal);
                Err(terminal)
            }
        }
    }

    fn reject(mut self, terminal: NativeTextTerminal) {
        // Physical ownership terminates before its conservative reservation
        // and visible waiter terminal are released.
        drop(self.product.take());
        if let Some(mut permit) = self.permit.take() {
            permit.reject(terminal);
        }
    }
}

impl Drop for FinalInsertGuard {
    fn drop(&mut self) {
        drop(self.product.take());
        if let Some(mut permit) = self.permit.take() {
            permit.reject(if thread::panicking() {
                NativeTextTerminal::WorkerPanicked
            } else {
                NativeTextTerminal::Abandoned
            });
        }
    }
}

#[cfg(feature = "execution-word-jit")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum IntegerEntryPurpose {
    Nomination,
    #[cfg(feature = "execution-word-jit")]
    MachineChild,
}

struct ProductionBuildRequest {
    source: RawBeamSha256,
    head: Option<(usize, u32)>,
    prepared: PreparedIntegerTextArtifactBuild,
}

#[allow(
    clippy::large_enum_variant,
    reason = "Bounded cold products retain their original payload; boxing adds a separate allocation and accounting owner"
)]
enum WorkerBuild {
    Production(ProductionBuildRequest),
    #[cfg(feature = "scoped-term-control-jit")]
    TermProduction {
        source: RawBeamSha256,
        prepared: crate::compiler::term_text_provider::PreparedTermTextArtifactBuild,
    },
    #[cfg(feature = "scoped-transaction-jit")]
    TransactionProduction {
        source: RawBeamSha256,
        prepared: crate::compiler::transaction_text_provider::PreparedTransactionTextArtifactBuild,
    },
    #[cfg(test)]
    Test(TestBuild),
}

struct BuildCommand {
    permit: BuildPermit,
    declaration: VmNativeTextPrebuildDeclaration,
    build: WorkerBuild,
}

struct NativeCodeService {
    inner: Arc<ServiceInner>,
    sender: Mutex<Option<SyncSender<BuildCommand>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    _pairing: Option<NativeCodeBackendWitness>,
}

impl NativeCodeService {
    fn new(plan: Arc<VmNativeTextPlan>, witness: NativeCodeBackendWitness) -> Self {
        Self::construct(plan.clone(), plan.limits(), Some(witness))
    }

    #[cfg(test)]
    fn new_with_limits(plan: Arc<VmNativeTextPlan>, limits: VmNativeTextLimits) -> Self {
        Self::construct(plan, limits, None)
    }

    fn construct(
        plan: Arc<VmNativeTextPlan>,
        limits: VmNativeTextLimits,
        pairing: Option<NativeCodeBackendWitness>,
    ) -> Self {
        let physical = StorePhysicalAccounting::default();
        let mut state = StoreState::new(limits, physical);
        if pairing.is_some() {
            let capacity = limits.capacity().max_entries().get();
            let directories = (|| {
                let mut slots = Vec::new();
                slots.try_reserve_exact(capacity).ok()?;
                slots.resize_with(capacity, || BindingSlot::Free);
                let slots = slots.into_boxed_slice();
                let binding_bytes = allocation_bytes::<BindingSlot>(slots.len());
                let bytes = binding_bytes;
                #[cfg(feature = "execution-word-jit")]
                let (cold, cold_bytes, bytes) = {
                    let mut cold = Vec::new();
                    cold.try_reserve_exact(capacity).ok()?;
                    cold.resize_with(capacity, || None);
                    let cold = cold.into_boxed_slice();
                    let cold_bytes = allocation_bytes::<Option<ColdEntryObservation>>(cold.len());
                    let total = bytes.checked_add(cold_bytes)?;
                    (cold, cold_bytes, total)
                };
                let reservation = state
                    .reservation
                    .reserve_binding_metadata(limits, bytes)
                    .ok()?;
                #[cfg(feature = "execution-word-jit")]
                {
                    state.cold_entries = cold;
                    state.cold_directory_bytes = cold_bytes;
                    state.physical.record_cold_directory_creation(cold_bytes);
                }
                Some((slots, binding_bytes, reservation))
            })();
            if let Some((slots, binding_bytes, reservation)) = directories {
                state.reservation = reservation;
                state.bindings = slots;
                state.binding_directory_bytes = binding_bytes;
                state
                    .physical
                    .record_binding_directory_creation(binding_bytes);
            } else {
                state.lifecycle = ServiceLifecycle::Closed;
            }
        }
        let inner = Arc::new(ServiceInner {
            plan,
            accounting: ArtifactAccountingScope::new(),
            product_accounting: BuildProductAccounting::default(),
            #[cfg(feature = "execution-word-jit")]
            owned_source_filter: [const { std::sync::atomic::AtomicU64::new(0) }; 32],
            state: Mutex::new(state),
        });
        let (sender, receiver) = mpsc::sync_channel(limits.capacity().max_inflight_builds().get());
        let worker_inner = Arc::downgrade(&inner);
        let worker = thread::Builder::new()
            .name("dreamvm-native-code".to_owned())
            .spawn(move || worker_loop(receiver, worker_inner));
        match worker {
            Ok(worker) => Self {
                inner,
                sender: Mutex::new(Some(sender)),
                worker: Mutex::new(Some(worker)),
                _pairing: pairing,
            },
            Err(_) => {
                // Resource exhaustion at VM composition is an unavailable
                // optional execution tier, not permission to crash the VM.
                // The failed spawn drops the receiver; seal the empty store
                // so any private proof request falls back immediately.
                inner.close();
                Self {
                    inner,
                    sender: Mutex::new(None),
                    worker: Mutex::new(None),
                    _pairing: pairing,
                }
            }
        }
    }

    /// Prepare the one canonical eligible integer entry before source admission.
    ///
    /// This private boundary selects the lowest eligible source entry and seals
    /// its exact prepared Context and packet once. The worker consumes that
    /// build to produce the object, maps and P2 seal. Every pending result means
    /// the caller must continue in
    /// the interpreter; polling is test evidence, not scheduler blocking.
    #[cfg(any(test, feature = "nested-native-callers-consumer"))]
    fn request_module(
        &self,
        module: &DreamModule,
        bif_table: &BifTable,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> NativeTextRequest {
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => return self.inner.reject_invalid_source(),
        };
        {
            let mut state = lock(&self.inner.state);
            if let Some(request) = self.inner.join_existing_locked(&mut state, source) {
                increment_counter!(state.counters, requests);
                return request;
            }
            if state.lifecycle != ServiceLifecycle::Open {
                increment_counter!(state.counters, requests);
                increment_counter!(state.counters, closed_refusals);
                return NativeTextRequest::Bypass(NativeTextTerminal::StoreClosed);
            }
        }
        let prepared = match canonical_integer_build(module, bif_table, self.inner.plan.runtime()) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions),
            Err(_) => return NativeTextRequest::Bypass(NativeTextTerminal::BackendRejected),
        };
        self.submit(
            source,
            declaration,
            WorkerBuild::Production(ProductionBuildRequest {
                source,
                head: None,
                prepared,
            }),
        )
    }

    #[cfg(feature = "execution-word-jit")]
    fn request_integer_head(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> NativeTextRequest {
        self.request_integer_head_for(
            module,
            entry_ip,
            arity,
            bifs,
            declaration,
            IntegerEntryPurpose::Nomination,
        )
    }

    #[cfg(feature = "execution-word-jit")]
    fn request_integer_head_for(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        declaration: VmNativeTextPrebuildDeclaration,
        purpose: IntegerEntryPurpose,
    ) -> NativeTextRequest {
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return self.inner.reject_invalid_source();
        };
        let identity = AdmissionIdentity::integer_head(source, entry_ip, arity);
        {
            let mut state = lock(&self.inner.state);
            if let Some(request) = self.inner.join_identity_locked(&mut state, identity) {
                increment_counter!(state.counters, requests);
                return request;
            }
            if state.lifecycle != ServiceLifecycle::Open {
                return NativeTextRequest::Bypass(NativeTextTerminal::StoreClosed);
            }
        }
        let Some(head) = module.function_at_ip(entry_ip) else {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        };
        if head.arity != arity || module.label_offsets.get(&head.entry) != Some(&entry_ip) {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        }
        let prepared = match PreparedIntegerTextArtifactBuild::prepare(
            module,
            head,
            bifs,
            self.inner.plan.runtime().clone(),
        ) {
            Ok(prepared) => prepared,
            Err(IntegerTextProviderError::Unsupported) => {
                return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
            }
            Err(IntegerTextProviderError::Lowering | IntegerTextProviderError::Statepoints) => {
                // Immutable source and sealed-proof rejection cannot improve
                // on the next call. Remember this exact head/generation through
                // the existing refusal path rather than recompiling per call.
                return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
            }
            Err(_) => return NativeTextRequest::Bypass(NativeTextTerminal::BackendRejected),
        };
        if purpose == IntegerEntryPurpose::Nomination
            && prepared
                .statepoints()
                .execution()
                .iter()
                .find(|member| member.source.entry == head.entry)
                .is_some_and(|member| integer_member_is_short_scalar_leaf(module, member))
        {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        }
        self.submit(
            source,
            declaration,
            WorkerBuild::Production(ProductionBuildRequest {
                source,
                head: Some((entry_ip, arity)),
                prepared,
            }),
        )
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn request_term_head(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> NativeTextRequest {
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return self.inner.reject_invalid_source();
        };
        {
            let mut state = lock(&self.inner.state);
            let existing = state
                .find_term_head(source, entry_ip, arity)
                .map(|index| state.entry(index).identity);
            if let Some(identity) = existing
                && let Some(request) = self.inner.join_identity_locked(&mut state, identity)
            {
                increment_counter!(state.counters, requests);
                return request;
            }
            if state.lifecycle != ServiceLifecycle::Open {
                return NativeTextRequest::Bypass(NativeTextTerminal::StoreClosed);
            }
        }
        let Some(head) = module.function_at_ip(entry_ip) else {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        };
        if head.arity != arity || module.label_offsets.get(&head.entry) != Some(&entry_ip) {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        }
        let prepared =
            match crate::compiler::term_text_provider::PreparedTermTextArtifactBuild::prepare(
                module,
                head,
                bifs,
                self.inner.plan.runtime().clone(),
            ) {
                Ok(prepared) => prepared,
                Err(crate::compiler::term_text_provider::TermTextProviderError::Source(
                    dreamvm_native_statepoint::TermControlRejection::Unsupported
                    | dreamvm_native_statepoint::TermControlRejection::Initialization,
                )) => return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions),
                Err(_) => return NativeTextRequest::Bypass(NativeTextTerminal::BackendRejected),
            };
        self.submit(
            source,
            declaration,
            WorkerBuild::TermProduction { source, prepared },
        )
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn selected_term_control_entry_ready(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        if state.occupied_term_entries == 0 {
            // No generation or head can be ready while the authoritative term
            // artifact directory is empty. Skip both directory lookups.
            return false;
        }
        let product = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;
        let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
        if state.cold_entries[range].iter().flatten().any(|row| {
            row.generation.matches(callable) && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
        }) {
            // A complete refusal in this exact generation proves that
            // directory discovery cannot make this route ready.
            return false;
        }
        state
            .find_term_head(source, entry_ip, arity)
            .is_some_and(|index| state.term_entry_ready(index, module, entry_ip, arity))
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn term_entry_ready(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        let Some(index) = state.find_term_head(source, entry_ip, arity) else {
            return false;
        };
        state.term_entry_ready(index, module, entry_ip, arity)
    }

    #[cfg(feature = "scoped-transaction-jit")]
    fn transaction_entry_ready(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        let Some(index) = state.find_product_head(
            source,
            entry_ip,
            arity,
            dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35,
        ) else {
            return false;
        };
        let EntryState::Owned { product, .. } = &state.entry(index).state else {
            return false;
        };
        let Some(StoredArtifact::Production(artifact)) = &product.artifact else {
            return false;
        };
        let Some((plan, _)) = artifact.transaction_packet() else {
            return false;
        };
        let Some(head) = module.function_at_ip(entry_ip) else {
            return false;
        };
        head.arity == arity
            && module.label_offsets.get(&head.entry) == Some(&entry_ip)
            && plan.execution().source.entry == head.entry
            && artifact.transaction_entry().is_some()
    }

    #[cfg(feature = "scoped-transaction-jit")]
    fn request_transaction_head(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        bifs: &BifTable,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> NativeTextRequest {
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return self.inner.reject_invalid_source();
        };
        {
            let mut state = lock(&self.inner.state);
            let existing = state
                .find_product_head(
                    source,
                    entry_ip,
                    arity,
                    dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35,
                )
                .map(|index| state.entry(index).identity);
            if let Some(identity) = existing
                && let Some(request) = self.inner.join_identity_locked(&mut state, identity)
            {
                increment_counter!(state.counters, requests);
                return request;
            }
            if state.lifecycle != ServiceLifecycle::Open {
                return NativeTextRequest::Bypass(NativeTextTerminal::StoreClosed);
            }
        }
        let Some(head) = module.function_at_ip(entry_ip) else {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        };
        if head.arity != arity || module.label_offsets.get(&head.entry) != Some(&entry_ip) {
            return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions);
        }
        let prepared = match crate::compiler::transaction_text_provider::PreparedTransactionTextArtifactBuild::prepare(module, head, bifs, self.inner.plan.runtime().clone(), declaration.metadata_bytes().get()) {
            Ok(prepared) => prepared,
            Err(_) => return NativeTextRequest::Bypass(NativeTextTerminal::BackendRejected),
        };
        self.submit(
            source,
            declaration,
            WorkerBuild::TransactionProduction { source, prepared },
        )
    }

    fn submit(
        &self,
        source: RawBeamSha256,
        declaration: VmNativeTextPrebuildDeclaration,
        build: WorkerBuild,
    ) -> NativeTextRequest {
        let identity = match &build {
            WorkerBuild::Production(request) if request.head.is_some() => {
                let (ip, arity) = request
                    .head
                    .expect("selected integer build retains its head");
                AdmissionIdentity::integer_head(source, ip, arity)
            }
            #[cfg(feature = "scoped-term-control-jit")]
            WorkerBuild::TermProduction { prepared, .. } => AdmissionIdentity {
                source,
                integer_head: None,
                canonical: Some(prepared.key().digest()),
                term_head: Some(prepared.entry_shape()),
                product: Some(dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30),
            },
            #[cfg(feature = "scoped-transaction-jit")]
            WorkerBuild::TransactionProduction { prepared, .. } => AdmissionIdentity {
                source,
                integer_head: None,
                canonical: Some(prepared.key().digest()),
                term_head: Some(prepared.entry_shape()),
                product: Some(dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35),
            },
            _ => AdmissionIdentity::integer(source),
        };
        let request = if identity == AdmissionIdentity::integer(source) {
            self.inner.admit(source, declaration)
        } else {
            self.inner.admit_identity(identity, declaration)
        };
        let NativeTextRequest::Pending(waiter) = request else {
            return request;
        };
        // A duplicate request joined the existing attempt and must not enqueue
        // another build. Only the first waiter has an unclaimed permit.
        if !waiter.builder {
            return NativeTextRequest::Pending(waiter);
        }
        let permit = if identity == AdmissionIdentity::integer(source) {
            self.inner.permit(source)
        } else {
            self.inner.permit_identity(identity)
        };
        let Some(permit) = permit else {
            return NativeTextRequest::Pending(waiter);
        };
        let mut command = BuildCommand {
            permit,
            declaration,
            build,
        };
        let Some(sender) = lock(&self.sender).as_ref().cloned() else {
            // Close or worker loss raced admission. A completed close already
            // assigned `StoreClosed`; otherwise this exact permit owns the
            // worker-unavailable terminal and releases the admitted row.
            command.permit.reject(NativeTextTerminal::WorkerUnavailable);
            return NativeTextRequest::Pending(waiter);
        };
        match sender.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(mut command)) | Err(TrySendError::Disconnected(mut command)) => {
                command.permit.reject(NativeTextTerminal::WorkerUnavailable);
            }
        }
        NativeTextRequest::Pending(waiter)
    }

    fn close(&self) {
        self.inner.close();
        // Disconnecting wakes the worker after any already-received command.
        // Queued permits are dropped and therefore terminalized if close did
        // not already do so.
        lock(&self.sender).take();
    }

    #[cfg(test)]
    fn disconnect_worker(&self) {
        lock(&self.sender).take();
    }

    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_integer_entry(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        self.observe_cold_product_entry(
            callable,
            entry_ip,
            arity,
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
        )
    }
    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_product_entry(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        product: dreamvm_native_code::NativeExecutionProduct,
    ) -> bool {
        let activated = callable.module();
        let BeamSourceIdentity::RawBeam(source) = activated.module().metadata.source_identity
        else {
            return false;
        };
        match activated.observe_cold_warmup(entry_ip, arity, product, INTEGER_COLD_OBSERVATIONS) {
            dreamvm_code_server::ColdWarmupObservation::Warming
            | dreamvm_code_server::ColdWarmupObservation::DeclinedForGeneration => false,
            dreamvm_code_server::ColdWarmupObservation::ReachedThreshold
            | dreamvm_code_server::ColdWarmupObservation::AtThreshold => {
                let mut state = lock(&self.inner.state);
                self.observe_cold_product_entry_at_threshold_locked(
                    &mut state, callable, source, entry_ip, arity, product,
                )
            }
            dreamvm_code_server::ColdWarmupObservation::Unmapped => {
                let mut state = lock(&self.inner.state);
                self.observe_cold_product_entry_locked(
                    &mut state, callable, source, entry_ip, arity, product,
                )
            }
        }
    }

    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_product_entry_at_threshold_locked(
        &self,
        state: &mut StoreState,
        callable: &dreamvm_code_server::CallableGenerationLease,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
        product: dreamvm_native_code::NativeExecutionProduct,
    ) -> bool {
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        if product == crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT {
            let start = state
                .cold_entries
                .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source < source));
            let end = start
                + state.cold_entries[start..]
                    .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source == source));
            if state.cold_entries[start..end].iter().flatten().any(|row| {
                row.product() == product
                    && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
                    && row.generation.matches(callable)
            }) {
                callable.module().record_cold_source_declined(product);
                return false;
            }
        }
        let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
        let row_index = state.cold_entries[range.clone()]
            .iter()
            .enumerate()
            .find_map(|(offset, row)| {
                row.as_ref()
                    .is_some_and(|row| row.generation.matches(callable))
                    .then_some(range.start + offset)
            });
        if let Some(index) = row_index {
            let pending = matches!(
                state.cold_entries[index]
                    .as_ref()
                    .expect("matched cold row remains present")
                    .policy,
                ColdEntryPolicy::Pending
            );
            let source_status = if pending {
                #[cfg(any(
                    feature = "scoped-term-control-jit",
                    feature = "scoped-transaction-jit"
                ))]
                let source_slot = match product {
                    crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT => {
                        state
                            .find_integer_head(source, entry_ip, arity)
                            .or_else(|| state.find_entry(source))
                    }
                    dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30 => {
                        #[cfg(feature = "scoped-term-control-jit")]
                        {
                            state.find_term_head(source, entry_ip, arity)
                        }
                        #[cfg(not(feature = "scoped-term-control-jit"))]
                        {
                            None
                        }
                    }
                    dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35 => {
                        state.find_product_head(source, entry_ip, arity, product)
                    }
                    dreamvm_native_code::NativeExecutionProduct::LegacyOwningAbi12 => None,
                };
                #[cfg(not(any(
                    feature = "scoped-term-control-jit",
                    feature = "scoped-transaction-jit"
                )))]
                let source_slot = state
                    .find_integer_head(source, entry_ip, arity)
                    .or_else(|| state.find_entry(source));
                source_slot.map(|slot| matches!(state.entry(slot).state, EntryState::Owned { .. }))
            } else {
                None
            };
            let row = state.cold_entries[index]
                .as_mut()
                .expect("matched cold row remains present");
            match row.policy {
                ColdEntryPolicy::InterpreterOnly => return false,
                ColdEntryPolicy::UnsupportedHead => {
                    callable
                        .module()
                        .mark_cold_declined_for_generation(entry_ip, arity, product);
                    return false;
                }
                ColdEntryPolicy::NoDefinitions => {
                    callable.module().record_cold_source_declined(product);
                    callable
                        .module()
                        .mark_cold_declined_for_generation(entry_ip, arity, product);
                    return false;
                }
                ColdEntryPolicy::Pending => match source_status {
                    Some(false) => return false,
                    Some(true) => {
                        row.policy = ColdEntryPolicy::InterpreterOnly;
                        return false;
                    }
                    None => row.policy = ColdEntryPolicy::Observing,
                },
                ColdEntryPolicy::Observing => {}
            }
            row.count = INTEGER_COLD_OBSERVATIONS;
            return true;
        }
        // The activated module retains the threshold across a directory miss.
        // Admission can retry without asking for a second threshold crossing.
        let Some(live) = state.prepare_cold_entry_slot() else {
            return false;
        };
        let insertion =
            cold_product_range(&state.cold_entries, source, entry_ip, arity, product).end;
        state.cold_entries[insertion..=live].rotate_right(1);
        state.cold_entries[insertion] = Some(ColdEntryObservation {
            #[cfg(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            ))]
            product,
            generation: callable.observe(),
            source,
            entry_ip,
            arity,
            count: INTEGER_COLD_OBSERVATIONS,
            policy: ColdEntryPolicy::Observing,
        });
        true
    }

    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_product_entry_locked(
        &self,
        state: &mut StoreState,
        callable: &dreamvm_code_server::CallableGenerationLease,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
        product: dreamvm_native_code::NativeExecutionProduct,
    ) -> bool {
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        if product == crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT {
            // Selected integer eligibility is source-wide. Other heads cannot
            // make a complete source refusal eligible, so check its cached
            // refusal across this source's rows only for that product.
            let start = state
                .cold_entries
                .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source < source));
            let end = start
                + state.cold_entries[start..]
                    .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source == source));
            if state.cold_entries[start..end].iter().flatten().any(|row| {
                row.product() == product
                    && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
                    && row.generation.matches(callable)
            }) {
                return false;
            }
        }
        let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
        let row_index = state.cold_entries[range.clone()]
            .iter()
            .enumerate()
            .find_map(|(offset, row)| {
                row.as_ref()
                    .is_some_and(|row| row.generation.matches(callable))
                    .then_some(range.start + offset)
            });
        if let Some(index) = row_index {
            let pending = matches!(
                state.cold_entries[index]
                    .as_ref()
                    .expect("matched cold row remains present")
                    .policy,
                ColdEntryPolicy::Pending
            );
            let source_status = if pending {
                #[cfg(any(
                    feature = "scoped-term-control-jit",
                    feature = "scoped-transaction-jit"
                ))]
                let source_slot = match product {
                    crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT => {
                        state
                            .find_integer_head(source, entry_ip, arity)
                            .or_else(|| state.find_entry(source))
                    }
                    dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30 => {
                        #[cfg(feature = "scoped-term-control-jit")]
                        {
                            state.find_term_head(source, entry_ip, arity)
                        }
                        #[cfg(not(feature = "scoped-term-control-jit"))]
                        {
                            None
                        }
                    }
                    dreamvm_native_code::NativeExecutionProduct::ScopedTransactionAbi35 => {
                        state.find_product_head(source, entry_ip, arity, product)
                    }
                    dreamvm_native_code::NativeExecutionProduct::LegacyOwningAbi12 => None,
                };
                #[cfg(not(any(
                    feature = "scoped-term-control-jit",
                    feature = "scoped-transaction-jit"
                )))]
                let source_slot = state
                    .find_integer_head(source, entry_ip, arity)
                    .or_else(|| state.find_entry(source));
                source_slot.map(|slot| matches!(state.entry(slot).state, EntryState::Owned { .. }))
            } else {
                None
            };
            let row = state.cold_entries[index]
                .as_mut()
                .expect("matched cold row remains present");
            match row.policy {
                ColdEntryPolicy::InterpreterOnly
                | ColdEntryPolicy::NoDefinitions
                | ColdEntryPolicy::UnsupportedHead => {
                    return false;
                }
                ColdEntryPolicy::Pending => match source_status {
                    Some(false) => return false,
                    Some(true) => {
                        // Positive readiness was checked separately against actual text.
                        row.policy = ColdEntryPolicy::InterpreterOnly;
                        return false;
                    }
                    None => row.policy = ColdEntryPolicy::Observing,
                },
                ColdEntryPolicy::Observing => {}
            }
            row.count = row.count.saturating_add(1).min(INTEGER_COLD_OBSERVATIONS);
            return row.count == INTEGER_COLD_OBSERVATIONS;
        }
        // A miss checks a bounded portion of the weak directory. If every row
        // remains live at capacity, repeated misses advance the cursor instead
        // of repeating a full-directory prune.
        let Some(live) = state.prepare_cold_entry_slot() else {
            return false;
        };
        let insertion =
            cold_product_range(&state.cold_entries, source, entry_ip, arity, product).end;
        state.cold_entries[insertion..=live].rotate_right(1);
        state.cold_entries[insertion] = Some(ColdEntryObservation {
            #[cfg(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            ))]
            product,
            generation: callable.observe(),
            source,
            entry_ip,
            arity,
            count: 1,
            policy: ColdEntryPolicy::Observing,
        });
        false
    }

    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_request_result(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        request: &NativeTextRequest,
    ) {
        self.observe_cold_product_result(
            callable,
            entry_ip,
            arity,
            request,
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
        )
    }
    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_product_result(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        request: &NativeTextRequest,
        product: dreamvm_native_code::NativeExecutionProduct,
    ) {
        self.observe_cold_product_result_with_scope(
            callable, entry_ip, arity, request, product, true,
        );
    }

    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_integer_head_result(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        request: &NativeTextRequest,
    ) {
        self.observe_cold_product_result_with_scope(
            callable,
            entry_ip,
            arity,
            request,
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
            false,
        );
    }

    #[cfg(feature = "execution-word-jit")]
    fn observe_cold_product_result_with_scope(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        request: &NativeTextRequest,
        product: dreamvm_native_code::NativeExecutionProduct,
        source_wide: bool,
    ) {
        let policy = match request {
            NativeTextRequest::Owned => ColdEntryPolicy::InterpreterOnly,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions) => {
                if source_wide {
                    ColdEntryPolicy::NoDefinitions
                } else {
                    ColdEntryPolicy::UnsupportedHead
                }
            }
            NativeTextRequest::Pending(_) => ColdEntryPolicy::Pending,
            NativeTextRequest::Bypass(_) => ColdEntryPolicy::Observing,
        };
        let BeamSourceIdentity::RawBeam(source) =
            callable.module().module().metadata.source_identity
        else {
            return;
        };
        let mut state = lock(&self.inner.state);
        let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
        if let Some(row) = state.cold_entries[range]
            .iter_mut()
            .flatten()
            .find(|row| row.generation.matches(callable))
        {
            if !matches!(
                row.policy,
                ColdEntryPolicy::InterpreterOnly
                    | ColdEntryPolicy::NoDefinitions
                    | ColdEntryPolicy::UnsupportedHead
            ) {
                row.policy = policy;
            }
            match row.policy {
                ColdEntryPolicy::NoDefinitions => {
                    if source_wide {
                        callable.module().record_cold_source_declined(product);
                    }
                    callable
                        .module()
                        .mark_cold_declined_for_generation(entry_ip, arity, product);
                }
                ColdEntryPolicy::UnsupportedHead => {
                    callable
                        .module()
                        .mark_cold_declined_for_generation(entry_ip, arity, product);
                }
                // Ownership ends cold observation, not ready-entry nomination.
                // The worker can finish between the probe and its request.
                ColdEntryPolicy::InterpreterOnly
                | ColdEntryPolicy::Observing
                | ColdEntryPolicy::Pending => {}
            }
            // InterpreterOnly also records successful ownership. Only an
            // explicit source rejection is a stable negative nomination fact.
            if matches!(
                row.policy,
                ColdEntryPolicy::NoDefinitions | ColdEntryPolicy::UnsupportedHead
            ) {
                callable
                    .module()
                    .record_native_nomination_refusal(entry_ip, arity, product);
            }
        }
    }

    #[cfg(feature = "execution-word-jit")]
    fn integer_entry_ready(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let state = lock(&self.inner.state);
        self.integer_entry_ready_locked(
            &state,
            module,
            source,
            entry_ip,
            arity,
            IntegerEntryPurpose::Nomination,
        )
    }

    #[cfg(feature = "execution-word-jit")]
    fn ready_integer_entry_without_nomination(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let state = lock(&self.inner.state);
        // A warming scoped term product still needs the original entry probe.
        // Only its existing settled refusal permits this bypass.
        #[cfg(feature = "scoped-term-control-jit")]
        if !cold_refusal_is_final(
            &state,
            callable,
            source,
            entry_ip,
            arity,
            dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30,
        ) {
            return false;
        }
        self.integer_entry_ready_locked(
            &state,
            module,
            source,
            entry_ip,
            arity,
            IntegerEntryPurpose::Nomination,
        )
    }

    #[cfg(feature = "execution-word-jit")]
    pub(crate) fn pending_integer_head_settled(
        &self,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
    ) -> Option<bool> {
        let state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return Some(false);
        }
        let Some(index) = state
            .find_integer_head(source, entry_ip, arity)
            .or_else(|| state.find_entry(source))
        else {
            return Some(false);
        };
        match &state.entry(index).state {
            EntryState::Building { .. } => None,
            EntryState::Owned { .. } => Some(true),
        }
    }

    #[cfg(feature = "execution-word-jit")]
    fn machine_child_integer_entry_ready(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> bool {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return false;
        };
        let state = lock(&self.inner.state);
        self.integer_entry_ready_locked(
            &state,
            module,
            source,
            entry_ip,
            arity,
            IntegerEntryPurpose::MachineChild,
        )
    }

    #[cfg(feature = "execution-word-jit")]
    fn integer_entry_ready_locked(
        &self,
        state: &StoreState,
        module: &DreamModule,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
        purpose: IntegerEntryPurpose,
    ) -> bool {
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        let Some(index) = state
            .find_integer_head(source, entry_ip, arity)
            .or_else(|| state.find_entry(source))
        else {
            return false;
        };
        let EntryState::Owned { product, .. } = &state.entry(index).state else {
            return false;
        };
        let Some(StoredArtifact::Production(artifact)) = &product.artifact else {
            return false;
        };
        let Some(packet) = artifact.integer_packet() else {
            return false;
        };
        let Some(text) = artifact.text.as_ref() else {
            return false;
        };
        let Some(head) = module.function_at_ip(entry_ip) else {
            return false;
        };
        if head.arity != arity || module.label_offsets.get(&head.entry) != Some(&entry_ip) {
            return false;
        }
        if let Some(member) = packet
            .execution()
            .iter()
            .find(|member| member.source.entry == head.entry)
        {
            // Diagnostic amortization policy over the complete sealed body.
            // Short scalar leaves cost less in ordinary dispatch than their
            // current native admission and binding boundary. Recursive bodies
            // and loops keep their existing nomination.
            if purpose == IntegerEntryPurpose::Nomination
                && integer_member_is_short_scalar_leaf(module, member)
            {
                return false;
            }
        }
        let identity = dreamvm_native_code::NativeFunctionIdentity::new(
            head.entry.0,
            dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerEntry,
        );
        text.integer_entry_bytes(identity).is_some()
    }

    #[cfg(feature = "execution-word-jit")]
    fn probe_integer_entry(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> IntegerEntryProbe {
        let activated = callable.module();
        let module = activated.module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return IntegerEntryProbe::DeclinedForGeneration;
        };
        let product = crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT;
        if activated.cold_observation_declined_for_generation(entry_ip, arity, product) {
            return IntegerEntryProbe::DeclinedForGeneration;
        }
        if !self.inner.source_may_be_owned(source) {
            match activated.observe_cold_warmup(entry_ip, arity, product, INTEGER_COLD_OBSERVATIONS)
            {
                dreamvm_code_server::ColdWarmupObservation::Warming => {
                    return IntegerEntryProbe::Declined;
                }
                dreamvm_code_server::ColdWarmupObservation::DeclinedForGeneration => {
                    return IntegerEntryProbe::DeclinedForGeneration;
                }
                observation => {
                    let mut state = lock(&self.inner.state);
                    return self.finish_probe_integer_entry_locked(
                        &mut state,
                        callable,
                        module,
                        source,
                        entry_ip,
                        arity,
                        product,
                        Some(observation),
                    );
                }
            }
        }
        let mut state = lock(&self.inner.state);
        self.finish_probe_integer_entry_locked(
            &mut state, callable, module, source, entry_ip, arity, product, None,
        )
    }

    #[cfg(feature = "execution-word-jit")]
    #[allow(
        clippy::too_many_arguments,
        reason = "keep locked probe state, optional pre-advanced warmup, and exact head explicit"
    )]
    fn finish_probe_integer_entry_locked(
        &self,
        state: &mut StoreState,
        callable: &dreamvm_code_server::CallableGenerationLease,
        module: &DreamModule,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
        product: dreamvm_native_code::NativeExecutionProduct,
        pre_observed: Option<dreamvm_code_server::ColdWarmupObservation>,
    ) -> IntegerEntryProbe {
        if state.lifecycle != ServiceLifecycle::Open {
            return IntegerEntryProbe::Declined;
        }
        let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
        if state.cold_entries[range].iter().flatten().any(|row| {
            matches!(row.policy, ColdEntryPolicy::UnsupportedHead)
                && row.generation.matches(callable)
        }) {
            callable
                .module()
                .mark_cold_declined_for_generation(entry_ip, arity, product);
            return IntegerEntryProbe::DeclinedForGeneration;
        }
        if self.integer_entry_ready_locked(
            state,
            module,
            source,
            entry_ip,
            arity,
            IntegerEntryPurpose::Nomination,
        ) {
            return IntegerEntryProbe::Ready;
        }
        let observation = pre_observed.unwrap_or_else(|| {
            callable.module().observe_cold_warmup(
                entry_ip,
                arity,
                product,
                INTEGER_COLD_OBSERVATIONS,
            )
        });
        let request = match observation {
            dreamvm_code_server::ColdWarmupObservation::Warming => {
                return IntegerEntryProbe::Declined;
            }
            dreamvm_code_server::ColdWarmupObservation::DeclinedForGeneration => {
                return IntegerEntryProbe::DeclinedForGeneration;
            }
            dreamvm_code_server::ColdWarmupObservation::ReachedThreshold
            | dreamvm_code_server::ColdWarmupObservation::AtThreshold => self
                .observe_cold_product_entry_at_threshold_locked(
                    state, callable, source, entry_ip, arity, product,
                ),
            dreamvm_code_server::ColdWarmupObservation::Unmapped => self
                .observe_cold_product_entry_locked(
                    state, callable, source, entry_ip, arity, product,
                ),
        };
        if request {
            IntegerEntryProbe::Request
        } else if cold_refusal_is_final(state, callable, source, entry_ip, arity, product) {
            IntegerEntryProbe::DeclinedForGeneration
        } else {
            IntegerEntryProbe::Declined
        }
    }

    /// Bind the retained original packet to this exact callable generation.
    /// This does not admit a native invocation or retain an idle callable owner.
    #[cfg(test)]
    pub(crate) fn bind_callable(
        &self,
        code_server: &mut dreamvm_code_server::CodeServer,
        callable: &dreamvm_code_server::CallableGenerationLease,
    ) -> Result<CodeBindingLease, SelectedBindingError> {
        self.bind_callable_head(code_server, callable, None)
    }

    fn bind_callable_head(
        &self,
        code_server: &mut dreamvm_code_server::CodeServer,
        callable: &dreamvm_code_server::CallableGenerationLease,
        head: Option<(usize, u32)>,
    ) -> Result<CodeBindingLease, SelectedBindingError> {
        self.bind_callable_product_head(code_server, callable, head, None)
    }

    fn bind_callable_product_head(
        &self,
        code_server: &mut dreamvm_code_server::CodeServer,
        callable: &dreamvm_code_server::CallableGenerationLease,
        head: Option<(usize, u32)>,
        product: Option<dreamvm_native_code::NativeExecutionProduct>,
    ) -> Result<CodeBindingLease, SelectedBindingError> {
        use SelectedBindingError as Error;
        let source = match callable.module().module().metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => return Err(Error::Source),
        };
        let pairing = self._pairing.as_ref().ok_or(Error::Unavailable)?;
        let open = {
            let mut state = lock(&self.inner.state);
            if state.lifecycle != ServiceLifecycle::Open {
                return Err(Error::Closed);
            }
            #[cfg(any(feature = "scoped-term-control-jit", feature = "scoped-transaction-jit"))]
            let index = match product {
                Some(product) => {
                    if product
                        == crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT
                    {
                        head.and_then(|(ip, arity)| state.find_integer_head(source, ip, arity))
                            .or_else(|| state.find_entry(source))
                    } else {
                        head.and_then(|(ip, arity)| {
                            state.find_product_head(source, ip, arity, product)
                        })
                    }
                }
                None => {
                    #[cfg(feature = "scoped-term-control-jit")]
                    let index =
                        head.and_then(|(ip, arity)| state.find_term_head(source, ip, arity));
                    #[cfg(not(feature = "scoped-term-control-jit"))]
                    let index = head.and_then(|(ip, arity)| {
                        state.find_product_head(
                            source,
                            ip,
                            arity,
                            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
                        )
                    });
                    index
                        .or_else(|| {
                            head.and_then(|(ip, arity)| state.find_integer_head(source, ip, arity))
                        })
                        .or_else(|| state.find_entry(source))
                }
            }
            .ok_or(Error::Unavailable)?;
            #[cfg(not(any(
                feature = "scoped-term-control-jit",
                feature = "scoped-transaction-jit"
            )))]
            let index = {
                let _ = product;
                head.and_then(|(ip, arity)| state.find_integer_head(source, ip, arity))
                    .or_else(|| state.find_entry(source))
                    .ok_or(Error::Unavailable)?
            };
            let identity = state.entry(index).identity;
            let artifact = match &state.entry(index).state {
                EntryState::Owned { product, .. } => match &product.artifact {
                    Some(StoredArtifact::Production(artifact)) => Arc::clone(artifact),
                    _ => return Err(Error::Unavailable),
                },
                EntryState::Building { .. } => return Err(Error::Unavailable),
            };
            let mut generation = None;
            for slot in &state.bindings {
                let BindingSlot::Owned(binding) = slot else {
                    continue;
                };
                let owner = binding
                    .generation
                    .as_ref()
                    .expect("admitted binding view retains its generation owner");
                if !owner
                    .admission
                    .as_ref()
                    .expect("live generation admission")
                    .matches_callable_activation(callable)
                {
                    continue;
                }
                if binding
                    .artifact
                    .as_ref()
                    .is_some_and(|owned| Arc::ptr_eq(owned, &artifact))
                {
                    return Ok(CodeBindingLease {
                        binding: Arc::clone(binding),
                    });
                }
                if generation.is_none() {
                    generation = Some(Arc::clone(owner));
                }
            }
            let Some(slot) = state
                .bindings
                .iter()
                .position(|slot| matches!(slot, BindingSlot::Free))
            else {
                // A purged generation never binds again, so its views are the
                // only slots that can be recovered. Retire them outside the
                // lock and retry once.
                let expired = state.take_expired_bindings();
                drop(state);
                if expired.is_empty() {
                    return Err(Error::Capacity);
                }
                for binding in expired {
                    self.inner.retire_binding(binding);
                }
                return self.bind_callable_product_head(code_server, callable, head, product);
            };
            let owner_bytes = if generation.is_some() {
                0
            } else {
                u64::try_from(size_of::<GenerationBindingOwner>()).map_err(|_| Error::Capacity)?
            };
            let view_bytes =
                u64::try_from(size_of::<SelectedBinding>()).map_err(|_| Error::Capacity)?;
            #[cfg(feature = "scoped-transaction-jit")]
            let view_bytes = if let Some((plan, _)) = artifact.transaction_packet() {
                let table_bytes = plan
                    .sites()
                    .len()
                    .checked_mul(size_of::<Option<dreamvm_interp::NativeTransactionOperation>>())
                    .and_then(|bytes| u64::try_from(bytes).ok())
                    .ok_or(Error::Capacity)?;
                view_bytes.checked_add(table_bytes).ok_or(Error::Capacity)?
            } else {
                view_bytes
            };
            let bytes = owner_bytes.checked_add(view_bytes).ok_or(Error::Capacity)?;
            let reservation = state
                .reservation
                .reserve_binding_metadata(state.limits, bytes)
                .map_err(|_| Error::Capacity)?;
            state.reservation = reservation;
            state.bindings[slot] = BindingSlot::Opening;
            BindingOpen {
                identity,
                inner: Arc::clone(&self.inner),
                artifact,
                generation,
                slot,
                owner_bytes,
                view_bytes,
                committed: false,
            }
        };
        open.artifact
            .packet
            .as_ref()
            .expect("retained original packet")
            .bind(callable.module().module())?;
        #[cfg(feature = "scoped-transaction-jit")]
        let transaction_operations = match open.artifact.transaction_packet() {
            Some((plan, costs)) => Some(bind_transaction_operations(
                plan,
                costs,
                callable.module().module(),
            )?),
            None => None,
        };
        let reject = |refusal: dreamvm_code_server::NativeGenerationBindingRefusal| {
            drop(refusal.request);
            Error::Generation(refusal.reason)
        };
        let mut open = open;
        if let Some(generation) = open.generation.as_ref() {
            let admission = generation
                .admission
                .as_ref()
                .expect("retained generation owner has its admission");
            code_server
                .revalidate_native_generation_admission(
                    callable,
                    admission,
                    pairing.prepare_generation_join(),
                )
                .map_err(reject)?;
        } else {
            let claim = code_server
                .prepare_native_generation_binding(callable, pairing.prepare_generation_join())
                .map_err(reject)?;
            let admission = code_server
                .finish_native_generation_binding(claim)
                .map_err(reject)?;
            if !admission.matches_callable_activation(callable) {
                return Err(Error::Source);
            }
            self.inner
                .product_accounting
                .record_generation_owner_creation(open.owner_bytes);
            open.generation = Some(Arc::new(GenerationBindingOwner {
                admission: Some(admission),
                control_bytes: open.owner_bytes,
                accounting: self.inner.product_accounting.clone(),
                retirement: Mutex::new(None),
            }));
        }
        let mut state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return Err(Error::Closed);
        }
        if !matches!(state.bindings[open.slot], BindingSlot::Opening) {
            return Err(Error::Closed);
        }
        let index = state
            .find_identity(open.identity)
            .ok_or(Error::Unavailable)?;
        let belongs = matches!(&state.entry(index).state,
            EntryState::Owned { product, .. } if matches!(&product.artifact,
                Some(StoredArtifact::Production(artifact)) if Arc::ptr_eq(artifact, &open.artifact)));
        if !belongs {
            return Err(Error::Unavailable);
        }
        let binding = Arc::new(SelectedBinding {
            artifact: Some(Arc::clone(&open.artifact)),
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_operations,
            generation: open.generation.take(),
            slot: open.slot,
            control_bytes: open.view_bytes,
            accounting: self.inner.product_accounting.clone(),
            retirement: Mutex::new(None),
        });
        self.inner
            .product_accounting
            .record_binding_view_creation(open.view_bytes);
        state.bindings[open.slot] = BindingSlot::Owned(Arc::clone(&binding));
        open.owner_bytes = 0;
        open.committed = true;
        drop(state);
        Ok(CodeBindingLease { binding })
    }

    #[cfg(test)]
    fn snapshot(&self) -> NativeCodeServiceSnapshot {
        let state = lock(&self.inner.state);
        NativeCodeServiceSnapshot {
            lifecycle: state.lifecycle,
            reservation: state.reservation,
            counters: state.counters,
            building_entries: state
                .entries
                .iter()
                .flatten()
                .filter(|entry| matches!(&entry.state, EntryState::Building { .. }))
                .count(),
            owned_entries: state
                .entries
                .iter()
                .flatten()
                .filter(|entry| matches!(&entry.state, EntryState::Owned { .. }))
                .count(),
            live_outcomes: state.outcomes.iter().flatten().count(),
            live_permits: state.live_permits,
            physical: state.physical.snapshot(),
            artifact_accounting: self.inner.accounting.observation(),
            product_accounting: self.inner.product_accounting.snapshot(),
        }
    }
}

impl NativeCodeServiceLifecycle for NativeCodeService {
    fn begin_close(&self) {
        self.close();
    }
}

impl Drop for NativeCodeService {
    fn drop(&mut self) {
        self.close();
        if let Some(worker) = lock(&self.worker).take() {
            let _ = worker.join();
        }
    }
}

fn worker_loop(receiver: Receiver<BuildCommand>, inner: Weak<ServiceInner>) {
    while let Ok(command) = receiver.recv() {
        execute_build(command, &inner);
    }
}

fn execute_build(mut command: BuildCommand, inner: &Weak<ServiceInner>) {
    if !command.permit.is_active() {
        command.permit.resolved = true;
        return;
    }
    let build = catch_unwind(AssertUnwindSafe(|| {
        build_product(
            command.build,
            command.declaration,
            inner,
            command.permit.source,
        )
    }));
    let (product, panic_before_insert) = match build {
        Ok(Ok(product)) => product,
        Ok(Err(terminal)) => {
            command.permit.reject(terminal);
            return;
        }
        Err(_) => {
            command.permit.reject(NativeTextTerminal::WorkerPanicked);
            return;
        }
    };
    let guard = FinalInsertGuard::new(command.permit, product);
    if panic_before_insert {
        let mut guard = Some(guard);
        let result = catch_unwind(AssertUnwindSafe(|| {
            panic!("injected final-insert panic");
        }));
        debug_assert!(result.is_err());
        guard
            .take()
            .expect("injected panic retains final guard")
            .reject(NativeTextTerminal::WorkerPanicked);
        return;
    }
    let _ = guard.insert();
}

// Source preparation and live word transport share the selected exclusion for
// certain handoffs and entries containing unsupported integer instructions.
fn integer_entry_is_declined_before_nomination(
    instructions: &[dreamvm_ir::Instruction],
    bifs: &BifTable,
) -> bool {
    use dreamvm_ir::Instruction;
    let passthrough = instructions.iter().all(|instruction| {
        matches!(
            instruction,
            Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::DebugLine { .. }
                | Instruction::CallExtOnly { .. }
        )
    });
    let literal_handoff = instructions
        .iter()
        .take_while(|instruction| {
            matches!(
                instruction,
                Instruction::Label { .. }
                    | Instruction::Line { .. }
                    | Instruction::DebugLine { .. }
                    | Instruction::Move { .. }
                    | Instruction::Swap { .. }
                    | Instruction::Allocate { .. }
                    | Instruction::AllocateHeap { .. }
                    | Instruction::Deallocate { .. }
            )
        })
        .any(|instruction| {
            matches!(instruction,
                Instruction::Move { src: dreamvm_ir::Operand::Literal(value), .. }
                    if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_))
            )
        });
    passthrough
        || literal_handoff
        || instructions.iter().any(|instruction| {
            crate::execution_word_lowering::validate_integer_instruction(instruction, bifs).is_err()
        })
}

// Share the existing nomination policy with production selection so an entry
// that this runtime always declines cannot occupy the source's sole artifact.
fn integer_member_is_short_scalar_leaf(
    module: &DreamModule,
    member: &dreamvm_ir::CompilerExecutionIr,
) -> bool {
    let range = member.instruction_range();
    member.instructions().len() <= 16
        && module.instructions[range.start.index()..range.end.index()]
            .iter()
            .all(|instruction| {
                use dreamvm_ir::Instruction;
                matches!(
                    instruction,
                    Instruction::Label { .. }
                        | Instruction::Line { .. }
                        | Instruction::Move { .. }
                        | Instruction::IsInteger { .. }
                        | Instruction::IsEqExact { .. }
                        | Instruction::IsGe { .. }
                        | Instruction::IsLt { .. }
                        | Instruction::GcBif1 { .. }
                        | Instruction::GcBif2 { .. }
                        | Instruction::Bif1 { .. }
                        | Instruction::Bif2 { .. }
                        | Instruction::Return
                )
            })
}

fn canonical_integer_build(
    module: &DreamModule,
    bif_table: &BifTable,
    runtime: &dreamvm_native_code::RuntimeIdentity,
) -> Result<Option<PreparedIntegerTextArtifactBuild>, IntegerTextProviderError> {
    let mut after = None;
    loop {
        let Some(head) = module
            .functions
            .iter()
            .filter(|function| after.is_none_or(|entry| function.entry.0 > entry))
            .min_by_key(|function| function.entry.0)
        else {
            return Ok(None);
        };
        after = Some(head.entry.0);
        match PreparedIntegerTextArtifactBuild::prepare(module, head, bif_table, runtime.clone()) {
            Ok(prepared) => {
                let Some(range) = module.function_instruction_range(head) else {
                    continue;
                };
                if integer_entry_is_declined_before_nomination(
                    &module.instructions[range],
                    bif_table,
                ) {
                    continue;
                }
                if prepared
                    .statepoints()
                    .execution()
                    .iter()
                    .find(|member| member.source.entry == head.entry)
                    .is_some_and(|member| integer_member_is_short_scalar_leaf(module, member))
                {
                    continue;
                }
                return Ok(Some(prepared));
            }
            Err(IntegerTextProviderError::Unsupported) => {}
            Err(error) => return Err(error),
        }
    }
}

fn build_product(
    build: WorkerBuild,
    declaration: VmNativeTextPrebuildDeclaration,
    inner: &Weak<ServiceInner>,
    _source: RawBeamSha256,
) -> Result<(BuildProduct, bool), NativeTextTerminal> {
    match build {
        WorkerBuild::Production(request) => {
            let inner = inner.upgrade().ok_or(NativeTextTerminal::StoreClosed)?;
            let key = request.prepared.key().clone();
            if key.beam() != request.source {
                return Err(NativeTextTerminal::InvalidSourceIdentity);
            }
            let max_object_bytes =
                usize::try_from(declaration.object_bytes().get()).map_err(|_| {
                    NativeTextTerminal::Capacity(VmNativeTextBudgetDimension::ObjectBytes)
                })?;
            let emitted = request
                .prepared
                .emit(max_object_bytes)
                .map_err(|_| NativeTextTerminal::BackendRejected)?;
            let statepoints = emitted.statepoints;
            let artifact = emitted.artifact;
            finish_selected_product(
                &inner,
                request.source,
                &key,
                artifact,
                SelectedPacket::Integer {
                    packet: statepoints,
                    scalar_binary_sites: emitted.scalar_binary_sites,
                },
                0,
                SelectedProductProof::Integer(emitted.machine_child_proof),
            )
        }
        #[cfg(feature = "scoped-term-control-jit")]
        WorkerBuild::TermProduction { source, prepared } => {
            let inner = inner.upgrade().ok_or(NativeTextTerminal::StoreClosed)?;
            let key = prepared.key().clone();
            if key.beam() != source {
                return Err(NativeTextTerminal::InvalidSourceIdentity);
            }
            let max = usize::try_from(declaration.object_bytes().get()).map_err(|_| {
                NativeTextTerminal::Capacity(VmNativeTextBudgetDimension::ObjectBytes)
            })?;
            let emitted = prepared
                .emit(max)
                .map_err(|_| NativeTextTerminal::BackendRejected)?;
            finish_selected_product(
                &inner,
                source,
                &key,
                emitted.artifact,
                SelectedPacket::Term(emitted.packet),
                0,
                SelectedProductProof::None,
            )
        }
        #[cfg(feature = "scoped-transaction-jit")]
        WorkerBuild::TransactionProduction { source, prepared } => {
            let inner = inner.upgrade().ok_or(NativeTextTerminal::StoreClosed)?;
            let key = prepared.key().clone();
            if key.beam() != source {
                return Err(NativeTextTerminal::InvalidSourceIdentity);
            }
            let max = usize::try_from(declaration.object_bytes().get()).map_err(|_| {
                NativeTextTerminal::Capacity(VmNativeTextBudgetDimension::ObjectBytes)
            })?;
            let emitted = prepared
                .emit(max)
                .map_err(|_| NativeTextTerminal::BackendRejected)?;
            finish_selected_product(
                &inner,
                source,
                &key,
                emitted.artifact,
                SelectedPacket::Transaction {
                    plan: emitted.plan,
                    costs: emitted.costs,
                },
                0,
                SelectedProductProof::Transaction(emitted.proof),
            )
        }
        #[cfg(test)]
        WorkerBuild::Test(build) => {
            let inner = inner.upgrade().ok_or(NativeTextTerminal::StoreClosed)?;
            build.run(_source, inner.product_accounting.clone())
        }
    }
}

enum SelectedProductProof {
    #[cfg(feature = "scoped-term-control-jit")]
    None,
    Integer(crate::compiler::integer_machine_child_proof::IntegerMachineChildObjectProof),
    #[cfg(feature = "scoped-transaction-jit")]
    Transaction(crate::compiler::transaction_text_provider::TransactionObjectProof),
}

fn finish_selected_product(
    inner: &Arc<ServiceInner>,
    source: RawBeamSha256,
    key: &dreamvm_native_code::PersistentArtifactKey,
    artifact: crate::StaticModuleArtifact,
    packet: SelectedPacket,
    transient_input_bytes: u64,
    proof: SelectedProductProof,
) -> Result<(BuildProduct, bool), NativeTextTerminal> {
    let artifact = match proof {
        SelectedProductProof::Integer(proof) => {
            crate::safe_artifact_loader::load_machine_child_artifact_for_store(
                artifact,
                proof,
                &inner.accounting,
            )
        }
        #[cfg(feature = "scoped-transaction-jit")]
        SelectedProductProof::Transaction(proof) => {
            crate::safe_artifact_loader::load_transaction_artifact_for_store(
                artifact,
                proof,
                &inner.accounting,
            )
        }
        #[cfg(feature = "scoped-term-control-jit")]
        SelectedProductProof::None
            if key.dimensions().product
                != crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT =>
        {
            load_static_module_artifact_for_store(artifact, &inner.accounting)
        }
        #[cfg(feature = "scoped-term-control-jit")]
        SelectedProductProof::None => return Err(NativeTextTerminal::BackendRejected),
    }
    .map_err(|_| NativeTextTerminal::BackendRejected)?;
    if text_artifact_digest(&artifact) != key.digest() {
        return Err(NativeTextTerminal::BackendRejected);
    }
    #[cfg(feature = "scoped-transaction-jit")]
    let transaction_entry = match &packet {
        SelectedPacket::Transaction { plan, costs } => Some(
            artifact
                .qualify_transaction_extent(plan, costs)
                .ok_or(NativeTextTerminal::BackendRejected)?,
        ),
        _ => None,
    };
    let actuals = budget_actuals(&artifact);
    let mut actual = build_actual(actuals)?;
    let packet_bytes = packet
        .retained_heap_bytes()
        .and_then(|bytes| bytes.checked_add(size_of::<SelectedArtifactOwner>() as u64))
        .ok_or(NativeTextTerminal::ActualExceedsDeclaration)?;
    let metadata = actual
        .retained
        .metadata_bytes()
        .checked_add(packet_bytes)
        .ok_or(NativeTextTerminal::ActualExceedsDeclaration)?;
    actual.retained = VmNativeTextRetainedActual::new(
        actual.retained.text_mapped_bytes(),
        actual.retained.material_mapped_bytes(),
        metadata,
    )
    .map_err(|_| NativeTextTerminal::ActualExceedsDeclaration)?;
    actual.transient_build_bytes = actual
        .transient_build_bytes
        .checked_add(packet_bytes)
        .and_then(|bytes| bytes.checked_add(transient_input_bytes))
        .ok_or(NativeTextTerminal::ActualExceedsDeclaration)?;
    inner.product_accounting.record_creation(actual);
    let owner = Arc::new(SelectedArtifactOwner {
        text: Some(artifact),
        packet: Some(packet),
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_entry,
        actual,
        accounting: inner.product_accounting.clone(),
        retirement: Mutex::new(None),
    });
    Ok((
        BuildProduct::new(
            source,
            key.digest(),
            StoredArtifact::Production(owner),
            actual,
            inner.product_accounting.clone(),
        ),
        false,
    ))
}

fn build_actual(actual: TextArtifactBudgetActuals) -> Result<BuildActual, NativeTextTerminal> {
    let retained = VmNativeTextRetainedActual::new(
        actual.text.mapped_bytes,
        actual.material.map_or(0, |material| material.mapped_bytes),
        actual.metadata.retained_heap_bytes,
    )
    .map_err(|_| NativeTextTerminal::ActualExceedsDeclaration)?;
    if retained.retained_requested_bytes() != actual.retained_requested_bytes {
        return Err(NativeTextTerminal::ActualExceedsDeclaration);
    }
    Ok(BuildActual {
        retained,
        object_bytes: actual.object_bytes,
        transient_build_bytes: actual.transient_peak_bytes,
    })
}

fn actual_fits(declaration: VmNativeTextPrebuildDeclaration, actual: BuildActual) -> bool {
    actual.object_bytes <= declaration.object_bytes().get()
        && actual.retained.text_mapped_bytes() <= declaration.text_mapped_bytes().get()
        && actual.retained.material_mapped_bytes() <= declaration.material_mapped_bytes().get()
        && actual.retained.metadata_bytes() <= declaration.metadata_bytes().get()
        && actual.retained.retained_requested_bytes()
            <= declaration.retained_requested_bytes().get()
        && actual.transient_build_bytes <= declaration.transient_build_bytes().get()
}

fn reservation_terminal(error: VmNativeTextReservationError) -> NativeTextTerminal {
    match error {
        VmNativeTextReservationError::ArithmeticOverflow { dimension }
        | VmNativeTextReservationError::ArithmeticUnderflow { dimension }
        | VmNativeTextReservationError::ArtifactLimitExceeded { dimension, .. }
        | VmNativeTextReservationError::AggregateLimitExceeded { dimension, .. } => {
            NativeTextTerminal::Capacity(dimension)
        }
    }
}

fn allocation_bytes<T>(capacity: usize) -> u64 {
    let payload = capacity
        .checked_mul(size_of::<T>())
        .expect("an allocated fixed-slot vector has a representable payload");
    u64::try_from(payload).expect("the supported native-text target represents payloads in u64")
}

fn add_counter(counter: &mut u64, saturated: &mut bool, amount: u64) {
    if let Some(next) = counter.checked_add(amount) {
        *counter = next;
    } else {
        *counter = u64::MAX;
        *saturated = true;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
struct TestArtifact {
    drops: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl Drop for TestArtifact {
    fn drop(&mut self) {
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
enum TestBuild {
    Complete {
        actual: BuildActual,
        drops: Arc<std::sync::atomic::AtomicUsize>,
        panic_before_insert: bool,
    },
    Reject(NativeTextTerminal),
    Panic,
    Hold {
        entered: SyncSender<()>,
        release: Arc<(Mutex<bool>, std::sync::Condvar)>,
        actual: BuildActual,
        drops: Arc<std::sync::atomic::AtomicUsize>,
    },
}

#[cfg(test)]
impl TestBuild {
    fn run(
        &self,
        source: RawBeamSha256,
        accounting: BuildProductAccounting,
    ) -> Result<(BuildProduct, bool), NativeTextTerminal> {
        let artifact_key = ArtifactKeyDigest::new(source.into_bytes());
        match self {
            Self::Complete {
                actual,
                drops,
                panic_before_insert,
            } => Ok((
                BuildProduct::new(
                    source,
                    artifact_key,
                    StoredArtifact::Test(TestArtifact {
                        drops: Arc::clone(drops),
                    }),
                    *actual,
                    accounting,
                ),
                *panic_before_insert,
            )),
            Self::Reject(terminal) => Err(*terminal),
            Self::Panic => panic!("injected worker panic"),
            Self::Hold {
                entered,
                release,
                actual,
                drops,
            } => {
                let product = BuildProduct::new(
                    source,
                    artifact_key,
                    StoredArtifact::Test(TestArtifact {
                        drops: Arc::clone(drops),
                    }),
                    *actual,
                    accounting,
                );
                entered.send(()).expect("test receives worker checkpoint");
                let (released, wake) = &**release;
                let mut released = lock(released);
                while !*released {
                    released = wake
                        .wait(released)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                Ok((product, false))
            }
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct NativeCodeServiceSnapshot {
    lifecycle: ServiceLifecycle,
    reservation: VmNativeTextReservation,
    counters: NativeCodeServiceCounters,
    building_entries: usize,
    owned_entries: usize,
    live_outcomes: usize,
    live_permits: usize,
    physical: StorePhysicalSnapshot,
    artifact_accounting: TextArtifactAccountingObservation,
    product_accounting: BuildProductAccountingSnapshot,
}

#[cfg(feature = "scoped-transaction-jit")]
fn bind_transaction_operations(
    plan: &dreamvm_native_statepoint::TransactionPlan,
    costs: &crate::execution_word_lowering::transaction_control::TransactionSourceCosts,
    module: &DreamModule,
) -> Result<Box<[Option<dreamvm_interp::NativeTransactionOperation>]>, SelectedBindingError> {
    use dreamvm_native_statepoint::TransactionSiteKind;
    let binding = plan
        .execution()
        .bind(module)
        .map_err(|_| SelectedBindingError::Source)?;
    let mut operations = Vec::new();
    operations
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| SelectedBindingError::Capacity)?;
    if operations.capacity() != plan.sites().len() {
        return Err(SelectedBindingError::Capacity);
    }
    for (ordinal, site) in plan.sites().iter().enumerate() {
        let frontier = match site.kind {
            TransactionSiteKind::Frontier(frontier) => Some(frontier),
            TransactionSiteKind::ArithmeticCandidate => Some(
                plan.arithmetic_fallback(&binding, ordinal as u32)
                    .ok_or(SelectedBindingError::Source)?,
            ),
            _ if costs.conditional_catch_end(ordinal as u32) => {
                Some(dreamvm_native_statepoint::TransactionFrontier::CatchEnd)
            }
            _ => None,
        };
        let operation = if let Some(frontier) = frontier {
            let instruction = binding
                .resolve_instruction(site.source)
                .ok_or(SelectedBindingError::Source)?;
            Some(
                dreamvm_interp::bind_native_transaction_operation(frontier, instruction)
                    .ok_or(SelectedBindingError::Source)?,
            )
        } else {
            None
        };
        operations.push(operation);
    }
    Ok(operations.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    #[cfg(all(
        feature = "execution-word-jit",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod scalar_binary_lifecycle;

    #[cfg(all(
        feature = "execution-word-jit",
        feature = "test-observability",
        not(feature = "scoped-term-control-jit"),
        not(feature = "scoped-transaction-jit"),
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_census;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_execution;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        feature = "test-observability",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_completion;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        feature = "test-observability",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_refusal;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        feature = "test-observability",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_timeout;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        feature = "test-observability",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_observer;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        feature = "test-observability",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_step_cap;

    #[cfg(all(
        feature = "scoped-transaction-jit",
        feature = "test-observability",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    mod transaction_ring;

    use std::collections::{BTreeMap, BTreeSet};
    use std::num::{NonZeroU64, NonZeroUsize};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use dreamvm_ir::PortableModuleAtomImage;
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    use dreamvm_ir::lower;
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    use dreamvm_loader::parse_beam;
    use dreamvm_native_code::{
        Fingerprint, RuntimeIdentity, VmNativeTextArtifactLimits, VmNativeTextCapacityLimits,
        VmNativeTextMemoryLimits, VmNativeTextPlanExpectation,
    };
    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "scoped-term-control-jit",
        feature = "test-observability"
    ))]
    use dreamvm_native_code::{
        NativeBoundaryProbe, NativeBoundarySelector, NativeFunctionIdentity, NativeFunctionRole,
        NativeSourceLocation, SharedNativeDefinitionIdentity,
    };
    use erly_symbols::Atom;

    use super::*;

    fn plan() -> Arc<VmNativeTextPlan> {
        let runtime = RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "p3-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([3; 32]),
            bif_abi: Fingerprint::new([4; 32]),
        };
        Arc::new(
            VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
                .bind_runtime("28", "p3-test", BTreeMap::new())
                .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
                .expect("exact runtime produces a native-text plan"),
        )
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn production_plan(bif_table: &BifTable) -> Arc<VmNativeTextPlan> {
        let bif_abi = bif_table
            .abi_fingerprint()
            .expect("test BIF inventory is dense");
        let runtime = RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "p3-production-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: Fingerprint::new(*bif_abi.as_bytes()),
        };
        Arc::new(
            VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
                .bind_runtime("28", "p3-production-test", BTreeMap::new())
                .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
                .expect("exact runtime produces a native-text plan"),
        )
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn lowered_fixture_module(name: &str, bif_table: &BifTable) -> Arc<DreamModule> {
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed fixture must parse");
        Arc::new(lower(&repr, bif_table).expect("committed fixture must lower"))
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[derive(Clone, Copy)]
    enum ForwardingObserverChange {
        SelectedCallCount,
        DebuggerRegistration,
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    enum ForwardingObserverUpdate {
        TraceGeneration(u64),
        DebuggerSession(u32),
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    fn change_forwarding_observer(
        vm: &dreamvm_bif_erlang::vm_registries::VmRegistries,
        pid: &dreamvm_term::Pid,
        change: ForwardingObserverChange,
    ) -> Result<ForwardingObserverUpdate, String> {
        match change {
            ForwardingObserverChange::DebuggerRegistration => {
                let session = vm
                    .selected_debugger_register(
                        pid.clone(),
                        |candidate| candidate == pid,
                        Ok::<_, ()>,
                    )
                    .map_err(|()| "selected debugger registration commit failed".to_owned())?
                    .ok_or_else(|| "selected debugger was already registered".to_owned())?;
                if !vm.debugger_attachment_active() {
                    return Err("selected debugger registration did not attach".to_owned());
                }
                Ok(ForwardingObserverUpdate::DebuggerSession(session))
            }
            ForwardingObserverChange::SelectedCallCount => {
                use dreamvm_bif_erlang::trace::{
                    SelectedCallCountOperation, SelectedTraceCallPatternOptions,
                    SelectedTraceCallPatternPreparation, SelectedTracePatternPublication,
                    publish_selected_call_pattern_options_if_generation,
                    selected_trace_pattern_generation,
                };
                use dreamvm_trace::registry::{MetaTracer, MfaKey, SESSION_DEFAULT};

                let generation = selected_trace_pattern_generation(vm);
                let module = Atom::known("erlang");
                let function = Atom::known("++");
                let mut preparation = SelectedTraceCallPatternPreparation::default();
                if !preparation
                    .resume(&[(module, function, 2)], usize::MAX, |_| {})
                    .map_err(|_| "selected call-count rows could not be prepared".to_owned())?
                {
                    return Err("selected call-count preparation was incomplete".to_owned());
                }
                let key = MfaKey {
                    module: "erlang".to_owned(),
                    function: "++".to_owned(),
                    arity: 2,
                };
                let (next_generation, retired) =
                    publish_selected_call_pattern_options_if_generation(
                        vm,
                        generation,
                        SESSION_DEFAULT,
                        (
                            key,
                            SelectedTraceCallPatternOptions {
                                call_count: Some(SelectedCallCountOperation::Enable),
                                ..Default::default()
                            },
                            None::<&MetaTracer>,
                        ),
                        &mut preparation,
                        SelectedTracePatternPublication::Enable,
                        |_| {},
                    )
                    .map_err(|_| {
                        "selected call-count pattern publication was refused".to_owned()
                    })?;
                retired.retire().map_err(|_| {
                    "displaced selected call-count state panicked on retirement".to_owned()
                })?;
                if next_generation <= generation {
                    return Err(
                        "selected call-count publication did not advance generation".to_owned()
                    );
                }
                Ok(ForwardingObserverUpdate::TraceGeneration(next_generation))
            }
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    fn real_scheduler_forwarding_observer_change(change: ForwardingObserverChange) {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("callext_bif_loop", &bifs);
        let readback_module = lowered_fixture_module("apply_intercept_dispatch_test", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("the append observer fixture has a raw BEAM source"),
        };
        let head = module
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run")
            })
            .expect("real append loop head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("append loop entry offset");
        let arity = head.arity;
        let (start, end) = crate::compiler::function_instruction_range(&module, head);
        let append_offset = (start..end)
            .find(|offset| {
                matches!(&module.instructions[*offset], dreamvm_ir::Instruction::CallExt { dest, .. }
                    if module.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                        && module.atom_image.get(dest.function).unwrap().as_str() == "++"
                        && dest.arity == 2)
            })
            .expect("the exact append CallExt source");
        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider.upgrade().expect("integer service owner");
        let waiter = pending(service.request_integer_head(
            &module,
            entry_ip,
            arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("real append scheduler");
        let interpreter_module = Arc::clone(&module);
        let activated = scheduler
            .activate_portable_module(module)
            .expect("real append module publication");
        let callable = scheduler
            .code_server()
            .admit_current_module(&Atom::known("callext_bif_loop"))
            .expect("actual current append generation");
        assert!(
            provider
                .upgrade()
                .expect("service remains retained")
                .integer_entry_ready(&callable, entry_ip, arity),
            "the original entry is ready before observation changes"
        );
        let function = scheduler
            .atom_table()
            .intern("call_run")
            .expect("append wrapper atom");
        let singleton = Term::List {
            elements: vec![Term::SmallInteger(0)],
            tail: Box::new(Term::Nil),
        };
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[Term::Integer(4), singleton.clone()])
            .expect("ordinary wrapper entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("actual resident caller");
        let vm = Arc::clone(&scheduler.arc_environment().vm_registries);
        let generation_before = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm);
        let (qualified_tx, qualified_rx) = std::sync::mpsc::sync_channel(1);
        let (updated_tx, updated_rx) = std::sync::mpsc::sync_channel(1);
        execution_word_invocation::observation::begin_forward(source, append_offset);
        execution_word_invocation::observation::pause_on_next_forward_binding(
            qualified_tx,
            updated_rx,
        );
        let observer_pid = pid.clone();
        let updater_vm = Arc::clone(&vm);
        let updater = std::thread::spawn(move || {
            let update = qualified_rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|error| format!("forwarding binding was not reached: {error}"))
                .and_then(|()| change_forwarding_observer(&updater_vm, &observer_pid, change));
            let release = update
                .as_ref()
                .map(|_| ())
                .map_err(std::string::ToString::to_string);
            let _ = updated_tx.send(release);
            update
        });

        let reductions_before = vm.runtime_metrics.reductions_total();
        let mut actual = None;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    actual = Some(dreamvm_etf::owned_to_etf(value).expect("append result"));
                    break;
                }
                RunResult::Exited(owner, reason, _) if owner == pid => {
                    panic!("append exited abnormally after observer change: {reason:?}")
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("append raised after observer change: {error:?}")
                }
                _ => {}
            }
        }
        let native_reductions = vm.runtime_metrics.reductions_total() - reductions_before;
        assert_eq!(
            actual.expect("bounded append completion after observer change"),
            singleton,
            "the original selected BIF preserves its value"
        );
        let update = updater
            .join()
            .expect("observer updater completes without panic")
            .expect("actual observer publication succeeds");
        if let ForwardingObserverUpdate::TraceGeneration(generation) = &update {
            assert!(*generation > generation_before);
            assert_eq!(
                dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm),
                *generation,
                "the selected trace publication remains current"
            );
        }
        if matches!(&update, ForwardingObserverUpdate::TraceGeneration(_)) {
            let readback_owner = scheduler
                .activate_portable_module(readback_module)
                .expect("real trace readback apply module publication");
            let dynamic_apply = scheduler
                .atom_table()
                .intern("dynamic_apply")
                .expect("generic apply atom");
            let entry = scheduler
                .prepare_selected_direct_entry(
                    dynamic_apply,
                    &[
                        Term::Atom(Atom::known("erlang")),
                        Term::Atom(Atom::known("trace_info")),
                        Term::List {
                            elements: vec![
                                Term::Tuple(vec![
                                    Term::Atom(Atom::known("erlang")),
                                    Term::Atom(Atom::known("++")),
                                    Term::SmallInteger(2),
                                ]),
                                Term::Atom(Atom::known("call_count")),
                            ],
                            tail: Box::new(Term::Nil),
                        },
                    ],
                )
                .expect("trace_info readback through the real apply path");
            let driver =
                scheduler.spawn_activated_module(readback_owner, entry, Default::default());
            let mut call_count = None;
            for _ in 0..5000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == driver =>
                    {
                        let erly_etf::Term::Tuple(ref values) =
                            dreamvm_etf::owned_to_etf(value).expect("trace_info result")
                        else {
                            panic!("call_count readback must return a tuple");
                        };
                        assert_eq!(
                            values.first(),
                            Some(&erly_etf::Term::Atom(Atom::known("call_count")))
                        );
                        call_count = match values.get(1) {
                            Some(erly_etf::Term::SmallInteger(count)) => Some(i32::from(*count)),
                            Some(erly_etf::Term::Integer(count)) => Some(*count),
                            _ => None,
                        };
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == driver => {
                        panic!("trace_info readback raised {error:?}")
                    }
                    _ => {}
                }
            }
            assert_eq!(
                call_count,
                Some(3),
                "the three append calls after the initial host projection are observed"
            );
        }
        match update {
            ForwardingObserverUpdate::TraceGeneration(_) => {}
            ForwardingObserverUpdate::DebuggerSession(session) => {
                assert!(vm.debugger_attachment_active());
                assert!(
                    vm.selected_debugger_unregister(&pid, i64::from(session), |valid| {
                        Ok::<_, ()>(valid)
                    })
                    .expect("debugger unregister commit")
                );
                assert!(!vm.debugger_attachment_active());
            }
        }
        let counts = execution_word_invocation::observation::snapshot();
        assert_eq!(counts.forward_projections, 1, "{counts:?}");
        assert_eq!(counts.forward_source_debits, 1, "{counts:?}");
        assert_eq!(counts.forward_bif_debits, 0, "{counts:?}");
        assert!(
            counts.forward_misses > 0,
            "changed observer refuses reuse: {counts:?}"
        );
        assert!(
            counts.forward_fallbacks > 0,
            "the original source falls back: {counts:?}"
        );

        let mut interpreter_bifs = BifTable::new();
        interpreter_bifs.extend_process_bif_resolver();
        let interpreter_environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut interpreter = Scheduler::with_environment(
            dreamvm_atom_table::AtomTable::default(),
            interpreter_bifs,
            interpreter_environment,
        )
        .expect("interpreter comparison scheduler");
        let interpreter_activated = interpreter
            .activate_portable_module(interpreter_module)
            .expect("interpreter append module publication");
        let function = interpreter
            .atom_table()
            .intern("call_run")
            .expect("interpreter wrapper atom");
        let entry = interpreter
            .prepare_selected_direct_entry(function, &[Term::Integer(4), singleton.clone()])
            .expect("interpreter wrapper entry");
        let pid = interpreter
            .try_spawn_activated_boot_driver(interpreter_activated, entry)
            .expect("interpreter append process");
        let reductions_before = interpreter
            .vm_registries()
            .runtime_metrics
            .reductions_total();
        let mut interpreter_actual = None;
        for _ in 0..10000 {
            match interpreter.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    interpreter_actual =
                        Some(dreamvm_etf::owned_to_etf(value).expect("interpreter result"));
                    break;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("interpreter append raised: {error:?}")
                }
                _ => {}
            }
        }
        assert_eq!(
            interpreter_actual.expect("bounded interpreter append completion"),
            singleton
        );
        assert_eq!(
            native_reductions,
            interpreter
                .vm_registries()
                .runtime_metrics
                .reductions_total()
                - reductions_before,
            "live observer refusal preserves the ordinary whole-call debit"
        );
    }

    fn limits(max_entries: usize, max_inflight: usize) -> VmNativeTextLimits {
        let nz_usize = |value| NonZeroUsize::new(value).expect("test limit is nonzero");
        let nz_u64 = |value| NonZeroU64::new(value).expect("test limit is nonzero");
        let capacity = VmNativeTextCapacityLimits::new(
            nz_usize(max_entries),
            nz_usize(max_entries),
            nz_usize(max_inflight),
            nz_usize(max_inflight * 2),
            nz_usize(2),
        )
        .expect("test capacities are coherent");
        let artifact = VmNativeTextArtifactLimits::new(
            nz_u64(16),
            nz_u64(8),
            nz_u64(4),
            nz_u64(4),
            nz_u64(16),
            nz_u64(32),
        )
        .expect("test artifact envelope is coherent");
        let multiplier = u64::try_from(max_entries).expect("test count fits u64");
        let memory = VmNativeTextMemoryLimits::new(
            nz_u64(16 * multiplier),
            nz_u64(8 * multiplier),
            nz_u64(4 * multiplier),
            nz_u64(4 * multiplier),
            nz_u64(32 * multiplier),
        )
        .expect("test aggregate memory is coherent");
        VmNativeTextLimits::new(capacity, artifact, memory)
            .expect("test artifact fits aggregate limits")
    }

    fn declaration(limits: VmNativeTextLimits) -> VmNativeTextPrebuildDeclaration {
        limits.artifact().prebuild_declaration()
    }

    fn actual() -> BuildActual {
        BuildActual {
            retained: VmNativeTextRetainedActual::new(8, 4, 4)
                .expect("test actual has a checked retained sum"),
            object_bytes: 12,
            transient_build_bytes: 24,
        }
    }

    fn source(byte: u8) -> RawBeamSha256 {
        RawBeamSha256::new([byte; 32])
    }

    fn empty_module(source_identity: BeamSourceIdentity) -> Arc<DreamModule> {
        let name = Atom::from_utf8(b"native_store_empty").expect("test atom is valid");
        let image = PortableModuleAtomImage::new(vec![name.clone()])
            .expect("test module atom image is valid");
        let module_name = image.locus_of(&name).expect("module belongs to its image");
        let mut module = DreamModule::with_defaults(
            image,
            module_name,
            Vec::new(),
            Vec::new(),
            Default::default(),
        );
        module.metadata.source_identity = source_identity;
        Arc::new(module)
    }

    fn pending(request: NativeTextRequest) -> BuildWaiter {
        match request {
            NativeTextRequest::Pending(waiter) => waiter,
            NativeTextRequest::Owned => panic!("expected pending build, found owned artifact"),
            NativeTextRequest::Bypass(terminal) => {
                panic!("expected pending build, found bypass {terminal:?}")
            }
        }
    }

    fn await_terminal(waiter: &BuildWaiter) -> NativeTextTerminal {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match waiter.resolution() {
                WaitResolution::Terminal(terminal) => return terminal,
                WaitResolution::Pending if Instant::now() < deadline => thread::yield_now(),
                WaitResolution::Pending => panic!("worker did not resolve build before deadline"),
            }
        }
    }

    type TestRelease = Arc<(Mutex<bool>, std::sync::Condvar)>;
    type HeldBuild = (TestBuild, Receiver<()>, TestRelease);

    fn held_build(actual: BuildActual, drops: Arc<AtomicUsize>) -> HeldBuild {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        (
            TestBuild::Hold {
                entered: entered_tx,
                release: Arc::clone(&release),
                actual,
                drops,
            },
            entered_rx,
            release,
        )
    }

    fn release_build(release: &TestRelease) {
        let (released, wake) = &**release;
        *lock(released) = true;
        wake.notify_all();
    }

    fn await_drop(drops: &AtomicUsize, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while drops.load(Ordering::Relaxed) != expected && Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(drops.load(Ordering::Relaxed), expected);
    }

    fn await_closed(service: &NativeCodeService) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while service.snapshot().lifecycle != ServiceLifecycle::Closed && Instant::now() < deadline
        {
            thread::yield_now();
        }
        assert_eq!(service.snapshot().lifecycle, ServiceLifecycle::Closed);
    }

    fn assert_terminal_conserved(
        service: &NativeCodeService,
        waiter: BuildWaiter,
        terminal: NativeTextTerminal,
        physical_products: u64,
    ) {
        assert_eq!(await_terminal(&waiter), terminal);
        drop(waiter);
        let deadline = Instant::now() + Duration::from_secs(5);
        while service.snapshot().live_permits != 0 && Instant::now() < deadline {
            thread::yield_now();
        }
        let snapshot = service.snapshot();
        assert_eq!(snapshot.reservation, VmNativeTextReservation::empty());
        assert_eq!(snapshot.building_entries, 0);
        assert_eq!(snapshot.owned_entries, 0);
        assert_eq!(snapshot.live_outcomes, 0);
        assert_eq!(snapshot.live_permits, 0);
        assert_eq!(
            snapshot.product_accounting.products_created,
            physical_products
        );
        assert_eq!(
            snapshot.product_accounting.products_released,
            physical_products
        );
        assert_eq!(
            snapshot.product_accounting.text_mapped_bytes_created,
            snapshot.product_accounting.text_mapped_bytes_released
        );
        assert_eq!(
            snapshot.product_accounting.material_mapped_bytes_created,
            snapshot.product_accounting.material_mapped_bytes_released
        );
        assert_eq!(
            snapshot.product_accounting.metadata_bytes_created,
            snapshot.product_accounting.metadata_bytes_released
        );
        let state = lock(&service.inner.state);
        assert!(state.source_index.is_empty());
        assert!(state.artifact_index.is_empty());
    }

    #[test]
    fn same_key_joins_without_blocking_and_one_owner_is_retained() {
        let limits = limits(2, 2);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let drops = Arc::new(AtomicUsize::new(0));
        let (build, entered, release) = held_build(actual(), Arc::clone(&drops));
        let first =
            pending(service.submit(source(1), declaration(limits), WorkerBuild::Test(build)));
        entered
            .recv_timeout(Duration::from_secs(5))
            .expect("worker reaches deterministic build checkpoint");

        let second = pending(service.submit(
            source(1),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Panic),
        ));
        assert_eq!(first.resolution(), WaitResolution::Pending);
        assert_eq!(second.resolution(), WaitResolution::Pending);
        let building = service.snapshot();
        assert_eq!(building.counters.builders_admitted, 1);
        assert_eq!(building.counters.build_joiners, 1);
        assert_eq!(building.counters.duplicate_builds_avoided, 1);
        assert_eq!(building.building_entries, 1);
        #[cfg(feature = "scoped-term-control-jit")]
        {
            let state = lock(&service.inner.state);
            assert_eq!(state.entries.iter().flatten().count(), 1);
            assert_eq!(state.occupied_term_entries, 0);
            assert!(state.find_term_head(source(1), 9, 1).is_none());
        }

        release_build(&release);
        assert_eq!(await_terminal(&first), NativeTextTerminal::Owned);
        assert_eq!(await_terminal(&second), NativeTextTerminal::Owned);
        let owned = service.snapshot();
        assert_eq!(owned.owned_entries, 1);
        assert_eq!(owned.reservation.entries(), 1);
        assert_eq!(owned.reservation.inflight_builds(), 0);
        assert_eq!(owned.reservation.total_joiners(), 2);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert_eq!(owned.product_accounting.products_created, 1);
        assert_eq!(owned.product_accounting.products_released, 0);
        assert_eq!(
            owned.physical.source_index_capacity,
            lock(&service.inner.state).source_index.capacity()
        );
        assert_eq!(
            owned.physical.artifact_index_capacity,
            lock(&service.inner.state).artifact_index.capacity()
        );

        drop(first);
        drop(second);
        assert_eq!(service.snapshot().live_outcomes, 0);
        service.close();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        let closed = service.snapshot();
        assert_eq!(closed.lifecycle, ServiceLifecycle::Closed);
        assert_eq!(closed.reservation, VmNativeTextReservation::empty());
        assert_eq!(closed.product_accounting.products_released, 1);
        assert_eq!(
            closed.product_accounting.text_mapped_bytes_created,
            closed.product_accounting.text_mapped_bytes_released
        );
    }

    struct PairedFixtureFactory(Arc<Mutex<Option<Weak<NativeCodeService>>>>);
    struct PairedFixtureLifecycle(Arc<NativeCodeService>);
    impl NativeCodeServiceLifecycle for PairedFixtureLifecycle {
        fn begin_close(&self) {
            self.0.close();
        }
    }
    impl NativeCodeServiceBackendFactory for PairedFixtureFactory {
        fn build(
            &self,
            plan: Arc<VmNativeTextPlan>,
            witness: NativeCodeBackendWitness,
        ) -> Box<dyn NativeCodeServiceLifecycle> {
            let service = Arc::new(NativeCodeService::new(plan, witness));
            *lock(&self.0) = Some(Arc::downgrade(&service));
            Box::new(PairedFixtureLifecycle(service))
        }
    }
    struct BindingHarness {
        server: dreamvm_code_server::CodeServer,
        owner: dreamvm_native_code::NativeCodeServiceOwner,
        provider: Weak<NativeCodeService>,
        lease: dreamvm_term::SchedulerTermLease,
        _term: dreamvm_term::TermDomainOwner,
        _runtime: dreamvm_term::VmIdentityRuntimeOwner,
    }
    fn real_binding_harness(plan: &VmNativeTextPlan) -> BindingHarness {
        let slot = Arc::new(Mutex::new(None));
        let mut owner = NativeCodeServiceFactory::new(PairedFixtureFactory(Arc::clone(&slot)))
            .build(plan.clone());
        let vm = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(vm.clone());
        let (term, lease) = runtime
            .claim_term_domain_owner()
            .expect("actual VM term domain");
        let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
        let server = dreamvm_code_server::CodeServer::new_with_native_code(
            vm,
            atoms,
            owner
                .take_code_server_grant()
                .expect("same construction generation grant"),
        );
        let provider = lock(&slot).take().expect("fresh paired weak provider");
        BindingHarness {
            server,
            owner,
            provider,
            lease,
            _term: term,
            _runtime: runtime,
        }
    }
    fn publish_real_binding_module(harness: &mut BindingHarness, module: Arc<DreamModule>) {
        use dreamvm_code_server::{
            CodePermissionAdmission, CodePermissionPurpose, GenerationSealCompletion,
        };
        let info = module.loaded_info();
        let mut claim = harness
            .server
            .reserve_module_activation(module, info, None)
            .expect("actual module activation reservation");
        claim
            .prepare_activation(&harness.lease)
            .expect("real fixture literal activation");
        let token = harness
            .server
            .stage_activated(claim.into_prepared().expect("prepared real owner"))
            .expect("stage exact generation");
        let CodePermissionAdmission::Acquired(permission) = harness
            .server
            .try_code_permission(CodePermissionPurpose::Mutation)
        else {
            panic!("isolated mutation")
        };
        let mut tokens = vec![token];
        let (_, completion) = harness
            .server
            .prepare_staged_modules_for_publication(&permission, &mut tokens)
            .expect("exact publication preparation")
            .commit_and_seal();
        assert!(matches!(
            completion,
            GenerationSealCompletion::Sealed { .. }
        ));
        permission.release().expect("release publication authority");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    fn real_scheduler_fib_native(
        n: i32,
        capacity: usize,
        schedule_trace_boundary: bool,
    ) -> execution_word_invocation::observation::Counts {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let function = scheduler.atom_table().intern("fib").expect("fib atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Integer(n)])
            .expect("original direct entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original CLI boot-driver entry");
        if schedule_trace_boundary {
            scheduler
                .test_with_resident_mut_preserving_membership(&pid, |process| {
                    process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
                })
                .expect("the trace source remains seated");
        }
        execution_word_invocation::observation::begin(source, capacity);
        let mut last_outcome = String::new();
        let mut first_outcomes = Vec::new();
        for step in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    let actual =
                        dreamvm_etf::owned_to_etf(value).expect("original selected result");
                    let actual = match actual {
                        erly_etf::Term::Integer(value) => i64::from(value),
                        erly_etf::Term::SmallInteger(value) => i64::from(value),
                        other => panic!("unexpected fib value {other:?}"),
                    };
                    let expected = (0..n)
                        .fold((0i64, 1i64), |(previous, next), _| (next, previous + next))
                        .0;
                    assert_eq!(actual, expected);
                    return execution_word_invocation::observation::snapshot();
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real native fib raised {error:?}")
                }
                other => {
                    if step < 12 {
                        first_outcomes.push(format!("{other:?}"));
                    }
                    if step >= 9990 {
                        last_outcome = format!("{other:?}");
                    }
                }
            }
        }
        panic!(
            "real native fib did not finish within its bounded scheduler steps: first={first_outcomes:?}; last={last_outcome}; counts={:?}",
            execution_word_invocation::observation::snapshot()
        )
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_fib_native_yield_resume() {
        let counts = real_scheduler_fib_native(18, 256, false);
        assert!(counts.calls > 0, "actual generated calls: {counts:?}");
        assert!(counts.exits[0] > 0, "actual generated return: {counts:?}");
        assert!(counts.exits[1] > 0, "actual generated yield: {counts:?}");
        assert!(
            counts.resumes > 0,
            "original continuation resumed: {counts:?}"
        );
        assert_eq!(
            counts.scoped_entries + counts.quiet_refills,
            counts.calls,
            "every generated call uses a Dispatcher entry or a quiet refill: {counts:?}"
        );
        assert!(
            counts.quiet_refills > 0,
            "the real fib fixture continues after a budget without a slot exit: {counts:?}"
        );
        assert_eq!(counts.exits[4], 0, "no invalid generated refusal");
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_fib_native_schedule_trace_forces_publication() {
        let counts = real_scheduler_fib_native(18, 256, true);
        assert!(
            counts.resumes > 0,
            "a real boundary resumes native control: {counts:?}"
        );
        assert!(
            counts.exits[1] > 0,
            "generated code reaches its budget: {counts:?}"
        );
        assert_eq!(
            counts.quiet_refills, 0,
            "schedule tracing needs every boundary: {counts:?}"
        );
        assert_eq!(
            counts.calls, counts.scoped_entries,
            "every call uses its Dispatcher: {counts:?}"
        );
        assert_eq!(
            counts.exits[4], 0,
            "no invalid generated refusal: {counts:?}"
        );
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_fib_native_parent_capacity_deopt() {
        let counts = real_scheduler_fib_native(12, 1, false);
        assert!(counts.calls > 0, "actual generated calls: {counts:?}");
        assert!(
            counts.exits[3] > 0,
            "real bounded parent bank deopt: {counts:?}"
        );
        assert_eq!(counts.exits[4], 0, "no invalid generated refusal");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_fib_native_parent_boundaries() {
        // The root begins interpreted. fib(3) enters native fib(2), which
        // fills and pops its one parent seat; the root then calls fib(1).
        // fib(2) instead enters only the leaves fib(1) and fib(0), so its
        // zero-capacity bank exercises Return without a parent read.
        for (n, capacity) in [(3, 1), (2, 0)] {
            // The helper checks the original real fixture's exact result.
            let counts = real_scheduler_fib_native(n, capacity, false);
            assert_eq!(counts.calls, 2, "two native invocations: {counts:?}");
            assert_eq!(counts.exits[0], 2, "both native bodies return: {counts:?}");
            assert_eq!(counts.exits[4], 0, "no invalid refusal: {counts:?}");
            assert_eq!(counts.exits[3], 0, "bounded pop or leaf return: {counts:?}");
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_short_external_leaf_preserves_normal_tail_and_deopt() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let big = |value: i64| {
            erly_etf::Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: (value as u64).to_le_bytes().to_vec(),
            })
        };
        for (caller_name, function_name, args, expected, probe_callee) in [
            (
                "jit_callext_a",
                "run",
                vec![erly_etf::Term::Integer(50000), erly_etf::Term::Integer(0)],
                Some(erly_etf::Term::Integer(1250025000)),
                false,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![erly_etf::Term::Integer(7)],
                Some(erly_etf::Term::SmallInteger(17)),
                true,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![big(dreamvm_term::fixnum::FIXNUM_MAX - 5)],
                Some(big(dreamvm_term::fixnum::FIXNUM_MAX + 5)),
                true,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![erly_etf::Term::Atom(erly_symbols::Atom::known(
                    "not_integer",
                ))],
                None,
                true,
            ),
        ] {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let plan = production_plan(&bifs);
            let callee = lowered_fixture_module("jit_callext_b", &bifs);
            let caller = lowered_fixture_module(caller_name, &bifs);
            let source = match callee.metadata.source_identity {
                BeamSourceIdentity::RawBeam(source) => source,
                _ => panic!("real fixture source"),
            };
            let child_entry = callee
                .resolve_exported_function(&Atom::known("add"), 2)
                .expect("original exported leaf");
            let child_function = callee.function_at_ip(child_entry).unwrap();
            let mut child_instructions = callee.function_instruction_range(child_function).unwrap();
            let child_return = child_instructions
                .find(|ip| {
                    matches!(
                        callee.instructions.get(*ip),
                        Some(dreamvm_ir::Instruction::Return)
                    )
                })
                .expect("original charged B:add return");
            assert_eq!(
                dreamvm_interp::StandardCost::cost(&callee.instructions[child_return]),
                1,
                "the child stop is the original charged Return"
            );
            let expected_child_return_source = dreamvm_ir::InstructionSource {
                function: dreamvm_ir::FunctionSourceIdentity {
                    module: callee.semantic_identity(),
                    entry: child_function.entry,
                },
                offset: dreamvm_ir::InstructionOffset::new(child_return),
            };
            let (construction, provider) =
                execution_word_invocation::build_selected_integer((*plan).clone());
            if probe_callee {
                let service = provider.upgrade().expect("original service owner");
                assert!(matches!(
                    service.request_module(&callee, &bifs, declaration(plan.limits())),
                    NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
                ));
                drop(service);
            }
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("qualified real scheduler");
            scheduler
                .activate_portable_module(callee)
                .expect("original callee publication");
            let activated = scheduler
                .activate_portable_module(caller)
                .expect("original caller publication");
            let function = scheduler
                .atom_table()
                .intern(function_name)
                .expect("entry atom");
            let entry = scheduler
                .prepare_selected_direct_entry(function, &args)
                .expect("original direct entry");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .expect("ordinary entry");
            execution_word_invocation::observation::begin(source, 256);
            let mut finished = false;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, reason, value) if owner == pid => {
                        if let Some(expected) = &expected {
                            assert!(matches!(reason, SchedulerExitReason::Normal));
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(value).expect("original result"),
                                *expected
                            );
                            let counts = execution_word_invocation::observation::snapshot();
                            if caller_name == "jit_callext_a" {
                                // This cold recursive caller may reach B:add
                                // only through the distinct MachineChild
                                // purpose. Its source-filtered observations
                                // are optional because this case intentionally
                                // leaves admission to the original scheduler.
                                assert_eq!(
                                    counts.calls,
                                    counts.exits.iter().sum::<u64>(),
                                    "every observed child entry has one terminal: {counts:?}"
                                );
                                assert_eq!(
                                    counts.exits[2..],
                                    [0; 3],
                                    "only return and budget-yield terminals are valid: {counts:?}"
                                );
                                if let Some((status, actual_source)) = counts.entered_child_stop {
                                    assert_eq!(
                                        status, 1,
                                        "the small child stops only for budget: {counts:?}"
                                    );
                                    assert_eq!(
                                        actual_source, expected_child_return_source,
                                        "budget stop retains the actual charged B:add Return source"
                                    );
                                }
                            } else {
                                // Ordinary external dispatch declines this
                                // short leaf. The caller preserves normal,
                                // tail and overflow results through its path.
                                assert_eq!(
                                    counts.calls, 0,
                                    "short leaf stays portable: {counts:?}"
                                );
                                assert_eq!(counts.resumes, 0);
                                assert_eq!(counts.exits, [0; 5]);
                            }
                        } else {
                            let SchedulerExitReason::Abnormal(reason) = reason else {
                                panic!("noninteger guard must fail");
                            };
                            let reason =
                                dreamvm_etf::owned_to_etf(reason).expect("original exception");
                            let erly_etf::Term::Tuple(ref fields) = reason else {
                                panic!("function_clause reason shape");
                            };
                            assert_eq!(
                                fields.first(),
                                Some(&erly_etf::Term::Atom(erly_symbols::Atom::known(
                                    "function_clause"
                                )))
                            );
                        }
                        finished = true;
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        assert!(expected.is_none(), "external leaf raised {error:?}");
                        let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                            error
                        else {
                            panic!("noninteger guard has an owned exception terminal: {error:?}");
                        };
                        let (_, _, reason, stacktrace) = exception.into_parts();
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).expect("original exception reason"),
                            erly_etf::Term::Atom(erly_symbols::Atom::known("function_clause"))
                        );
                        assert!(matches!(
                            dreamvm_etf::owned_to_etf(stacktrace).expect("original stacktrace"),
                            erly_etf::Term::List { .. }
                        ));
                        finished = true;
                        break;
                    }
                    _ => {}
                }
            }
            assert!(
                finished,
                "external leaf exceeded original scheduler step bound"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_direct_short_external_leaf_declines_nomination() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let callee = lowered_fixture_module("jit_callext_b", &bifs);
        let BeamSourceIdentity::RawBeam(source) = callee.metadata.source_identity else {
            panic!("real fixture source");
        };
        let entry_ip = callee
            .resolve_exported_function(&Atom::known("add"), 2)
            .expect("original exported leaf");
        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider.upgrade().expect("original service owner");
        assert!(matches!(
            service.request_integer_head_for(
                &callee,
                entry_ip,
                2,
                &bifs,
                declaration(plan.limits()),
                IntegerEntryPurpose::Nomination,
            ),
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        drop(service);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        let activated = scheduler
            .activate_portable_module(callee)
            .expect("original callee publication");
        let function = scheduler.atom_table().intern("add").expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                function,
                &[erly_etf::Term::Integer(1), erly_etf::Term::Integer(2)],
            )
            .expect("ordinary direct entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("ordinary entry");

        execution_word_invocation::observation::begin(source, 256);
        let mut result = None;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, reason, value) if owner == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    result = Some(dreamvm_etf::owned_to_etf(value).expect("original result"));
                    break;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("ordinary short leaf raised {error:?}");
                }
                _ => {}
            }
        }
        assert_eq!(result, Some(erly_etf::Term::SmallInteger(3)));
        let counts = execution_word_invocation::observation::snapshot();
        assert_eq!(
            counts.calls, 0,
            "ordinary nomination stays portable: {counts:?}"
        );
        assert_eq!(counts.resumes, 0);
        assert_eq!(counts.exits, [0; 5]);
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_machine_child_non_small_stops_at_original_child_source() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;
        let run = |native: bool, acc: Term, interpreted: bool, plain_return: bool| {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let caller = lowered_fixture_module("jit_machine_child", &bifs);
            let (callee, child_name, child_arity, caller_name, caller_arity, entry_name) =
                if plain_return {
                    (
                        Arc::clone(&caller),
                        "plain_return",
                        1,
                        "plain_return_run",
                        1,
                        "plain_return_entry",
                    )
                } else {
                    (
                        lowered_fixture_module("jit_callext_b", &bifs),
                        "add",
                        2,
                        "scalar_run",
                        2,
                        "scalar_entry",
                    )
                };
            let child_module = callee.module_name().clone();
            let call_offset = caller
                .instructions
                .iter()
                .position(|instruction| {
                    matches!(instruction, dreamvm_ir::Instruction::CallExt { dest, .. }
                    if caller.atom(dest.function).is_some_and(|name| name.as_str() == child_name))
                })
                .unwrap();
            let observed_module = if plain_return { &caller } else { &callee };
            let BeamSourceIdentity::RawBeam(source) = observed_module.metadata.source_identity
            else {
                panic!("committed source");
            };
            let child_entry = callee
                .resolve_exported_function(&erly_symbols::Atom::known(child_name), child_arity)
                .unwrap();
            let expected_source = dreamvm_ir::InstructionSource {
                function: dreamvm_ir::FunctionSourceIdentity {
                    module: callee.semantic_identity(),
                    entry: callee.function_at_ip(child_entry).unwrap().entry,
                },
                offset: dreamvm_ir::InstructionOffset::new(child_entry),
            };
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut provider = None;
            let mut scheduler = if native {
                let plan = production_plan(&bifs);
                let (construction, service) =
                    execution_word_invocation::build_selected_integer((*plan).clone());
                let owner = service.upgrade().unwrap();
                for (module, name, arity, purpose) in [
                    (
                        &caller,
                        caller_name,
                        caller_arity,
                        IntegerEntryPurpose::Nomination,
                    ),
                    (
                        &callee,
                        child_name,
                        child_arity,
                        IntegerEntryPurpose::MachineChild,
                    ),
                ] {
                    let entry = module
                        .resolve_exported_function(&erly_symbols::Atom::known(name), arity)
                        .unwrap();
                    let waiter = pending(owner.request_integer_head_for(
                        module,
                        entry,
                        arity,
                        &bifs,
                        declaration(plan.limits()),
                        purpose,
                    ));
                    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
                }
                drop(owner);
                provider = Some(service);
                Scheduler::with_environment_and_native_code_service(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                    construction,
                )
                .unwrap()
            } else {
                Scheduler::with_environment(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                )
                .unwrap()
            };
            if !plain_return {
                scheduler.activate_portable_module(callee).unwrap();
            }
            let activated = scheduler.activate_portable_module(caller).unwrap();
            if let Some(service) = provider.as_ref().and_then(|provider| provider.upgrade()) {
                let callable = scheduler
                    .code_server()
                    .admit_current_module(&child_module)
                    .unwrap();
                assert!(
                    service.machine_child_integer_entry_ready(&callable, child_entry, child_arity),
                    "exact published closed leaf is ready"
                );
            }
            let function = scheduler.atom_table().intern(entry_name).unwrap();
            assert!(
                activated
                    .module()
                    .instructions
                    .get(call_offset)
                    .is_some_and(|instruction| {
                        let dreamvm_ir::Instruction::CallExt { dest, .. } = instruction else {
                            return false;
                        };
                        activated
                            .call_import(dest)
                            .is_some_and(|import| import.route() == 0)
                    }),
                "fresh source has no ordinary no-BIF hint"
            );
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[acc])
                .unwrap();
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .unwrap();
            if interpreted {
                struct Restore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
                impl Drop for Restore {
                    fn drop(&mut self) {
                        dreamvm_bif_erlang::restore_current_vm(self.0.take());
                    }
                }
                let _restore = Restore(dreamvm_bif_erlang::snapshot_current_vm());
                let environment = scheduler.arc_environment();
                dreamvm_bif_erlang::set_current_vm(Arc::clone(&environment.vm_registries));
                assert!(dreamvm_bif_erlang::breakpoint::set_interpreted(
                    erly_symbols::Atom::known("jit_callext_b"),
                    environment.code_load_epoch.as_atomic(),
                ));
            }
            execution_word_invocation::observation::begin(source, 256);
            let before = scheduler.vm_registries().runtime_metrics.reductions_total();
            let gc_before = scheduler.vm_registries().gc_accounting.totals().0;
            let mut outcome = None;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == pid =>
                    {
                        outcome = Some(Ok(dreamvm_etf::owned_to_etf(value).unwrap()));
                        break;
                    }
                    RunResult::Exited(owner, SchedulerExitReason::Abnormal(reason), _)
                        if owner == pid =>
                    {
                        let Term::Tuple(ref mut fields) =
                            dreamvm_etf::owned_to_etf(reason).unwrap()
                        else {
                            panic!("typed exit reason");
                        };
                        assert_eq!(fields.len(), 2);
                        let trace = fields.pop().unwrap();
                        outcome = Some(Err((fields.pop().unwrap(), trace)));
                        break;
                    }
                    RunResult::Exception(
                        owner,
                        dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
                    ) if owner == pid => {
                        let (_, _, reason, trace) = exception.into_parts();
                        outcome = Some(Err((
                            dreamvm_etf::owned_to_etf(reason).unwrap(),
                            dreamvm_etf::owned_to_etf(trace).unwrap(),
                        )));
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("unexpected exception {error:?}")
                    }
                    _ => {}
                }
            }
            let outcome = outcome.expect("bounded actual machine-child run");
            let reductions = scheduler.vm_registries().runtime_metrics.reductions_total() - before;
            assert_eq!(
                scheduler.vm_registries().gc_accounting.totals().0,
                gc_before,
                "these short runs perform no GC"
            );
            let counts = execution_word_invocation::observation::snapshot();
            if let Some(service) = provider.and_then(|provider| provider.upgrade()) {
                service.close();
                await_closed(&service);
            }
            (
                outcome,
                reductions,
                counts.entered_child_stop,
                expected_source,
                counts,
            )
        };
        let big = |value: u64| {
            Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: value.to_le_bytes().to_vec(),
            })
        };
        for (acc, expected) in [
            (Term::SmallInteger(7), Some(Term::SmallInteger(8))),
            (big(1u64 << 60), Some(big((1u64 << 60) + 1))),
            (
                Term::Float(erly_etf::EtfFloat::try_from(1.5).unwrap()),
                None,
            ),
            (Term::Atom(erly_symbols::Atom::known("not_integer")), None),
        ] {
            let native = run(true, acc.clone(), false, false);
            let control = run(false, acc.clone(), false, false);
            println!(
                "machine-child input={acc:?}, entered={:?}, original_source={:?}",
                native.2, native.3
            );
            assert_eq!(
                native.0, control.0,
                "full typed result/error and trace for {acc:?}"
            );
            assert_eq!(native.1, control.1, "semantic debits for {acc:?}");
            if let Some(expected) = expected {
                assert_eq!(native.0, Ok(expected));
            } else {
                let (reason, trace) = native.0.as_ref().unwrap_err();
                assert_eq!(
                    *reason,
                    Term::Atom(erly_symbols::Atom::known("function_clause"))
                );
                let Term::List { elements, .. } = trace else {
                    panic!("typed function_clause trace");
                };
                let Term::Tuple(top) = &elements[0] else {
                    panic!("typed top frame");
                };
                assert_eq!(
                    top[0],
                    Term::Atom(erly_symbols::Atom::known("jit_callext_b"))
                );
                assert_eq!(top[1], Term::Atom(erly_symbols::Atom::known("add")));
                assert_eq!(
                    top[2],
                    Term::List {
                        elements: vec![acc.clone(), Term::SmallInteger(1)],
                        tail: Box::new(Term::Nil)
                    }
                );
            }
            if !matches!(acc, Term::SmallInteger(_)) {
                assert_eq!(
                    native.2,
                    Some((3, native.3)),
                    "actual entered child deopts at its original entry before unpacking {acc:?}: {:?}",
                    native.4
                );
            }
        }
        let returned = run(true, Term::SmallInteger(7), false, true);
        let control = run(false, Term::SmallInteger(7), false, true);
        assert_eq!(returned.0, Ok(Term::SmallInteger(8)));
        assert_eq!(returned.0, control.0);
        assert_eq!(
            returned.1, control.1,
            "guard-free Return debit matches bytecode"
        );
        assert_eq!(
            returned.4.calls, 1,
            "child Return completes within the actual caller invocation"
        );
        assert_eq!(returned.4.resumes, 0, "no ordinary external-return resume");
        assert_eq!(returned.4.exits, [1, 0, 0, 0, 0]);
        let opaque_returned = run(true, big(1u64 << 60), false, true);
        let opaque_control = run(false, big(1u64 << 60), false, true);
        assert_eq!(opaque_returned.0, Ok(big((1u64 << 60) + 1)));
        assert_eq!(opaque_returned.0, opaque_control.0);
        assert_eq!(
            opaque_returned.1, opaque_control.1,
            "unpaid Label stop preserves the later Return debit"
        );
        assert_eq!(opaque_returned.2, Some((3, opaque_returned.3)));
        let native = run(true, big(1u64 << 60), true, false);
        let control = run(false, big(1u64 << 60), true, false);
        println!("machine-child interpreted-target entered={:?}", native.2);
        assert_eq!(
            native.0, control.0,
            "active registry retains ordinary dispatch"
        );
        assert_eq!(
            native.1, control.1,
            "active registry retains semantic debits"
        );
        assert_eq!(
            native.2, None,
            "active interpretation excludes machine entry"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_native_dictionary_deopt_matches_interpreted_slot_boundaries() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let run = |native: bool, recording: bool, iterations: i32| {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let module = lowered_fixture_module("dream_reduction_model_probe", &bifs);
            let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
                panic!("real dictionary source");
            };
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = if native {
                let plan = production_plan(&bifs);
                let (construction, provider) =
                    execution_word_invocation::build_selected_integer((*plan).clone());
                let service = provider.upgrade().unwrap();
                // This law compares entry and deopt debits, so finish the exact
                // head before running either side. A module request may prebuild
                // another function and leave this short run racing compilation.
                let entry = module
                    .resolve_function(&erly_symbols::Atom::known("pdkeys1"), 2)
                    .unwrap();
                match service.request_integer_head(
                    &module,
                    entry,
                    2,
                    &bifs,
                    declaration(plan.limits()),
                ) {
                    NativeTextRequest::Pending(waiter) => {
                        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned)
                    }
                    NativeTextRequest::Owned => {}
                    NativeTextRequest::Bypass(reason) => {
                        panic!("original dictionary native admission: {reason:?}")
                    }
                }
                Scheduler::with_environment_and_native_code_service(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                    construction,
                )
                .unwrap()
            } else {
                Scheduler::with_environment(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                )
                .unwrap()
            };
            let activated = scheduler.activate_portable_module(module).unwrap();
            let function = scheduler.atom_table().intern("pdkeys1").unwrap();
            let entry = scheduler
                .prepare_selected_direct_entry(
                    function,
                    &[
                        erly_etf::Term::Integer(iterations),
                        erly_etf::Term::SmallInteger(0),
                    ],
                )
                .unwrap();
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .unwrap();
            assert!(scheduler.test_set_save_calls_depth(&pid, recording.then_some(8)));
            execution_word_invocation::observation::begin(source, 256);
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, reason, value) if owner == pid => {
                        assert!(matches!(reason, SchedulerExitReason::Normal));
                        let result = dreamvm_etf::owned_to_etf(value).unwrap();
                        assert_eq!(
                            result,
                            if iterations == 0 {
                                erly_etf::Term::SmallInteger(0)
                            } else {
                                erly_etf::Term::Nil
                            }
                        );
                        let calls = execution_word_invocation::observation::snapshot().calls;
                        if native && iterations >= 1999 {
                            assert!(calls > 0, "actual default native entry");
                        }
                        return scheduler.vm_registries().runtime_metrics.reductions_total();
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("dictionary source failed: {error:?}")
                    }
                    _ => {}
                }
            }
            panic!("original scheduler bound must settle the unpaid source")
        };
        for recording in [false, true] {
            for iterations in [0, 1, 1999, 2000, 2001] {
                let interpreted = run(false, recording, iterations);
                let native = run(true, recording, iterations);
                assert_eq!(
                    native, interpreted,
                    "entry/body receipt at N={iterations}, recording={recording}"
                );
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_saved_call_send_keeps_the_original_sender_reductions() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};

        // sendop/2 passes self() to the loop so this process owns every Send.
        const SENDS: u8 = 4;
        let run = |native: bool| {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let module = lowered_fixture_module("dream_reduction_model_probe", &bifs);
            let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
                panic!("real Send source");
            };
            let loop_head = module
                .functions
                .iter()
                .find(|head| {
                    head.arity == 2
                        && module
                            .atom(head.name)
                            .is_some_and(|name| name.as_str() == "sendop_loop")
                })
                .expect("original recursive Send head");
            let entry_ip = *module
                .label_offsets
                .get(&loop_head.entry)
                .expect("original Send head entry");
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = if native {
                let plan = production_plan(&bifs);
                let (construction, provider) =
                    execution_word_invocation::build_selected((*plan).clone());
                let service = provider.upgrade().expect("original selected service");
                match service.request_term_head(
                    &module,
                    entry_ip,
                    loop_head.arity,
                    &bifs,
                    declaration(plan.limits()),
                ) {
                    NativeTextRequest::Pending(waiter) => {
                        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned)
                    }
                    NativeTextRequest::Owned => {}
                    NativeTextRequest::Bypass(reason) => {
                        panic!("original Send head admission: {reason:?}")
                    }
                }
                Scheduler::with_environment_and_native_code_service(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                    construction,
                )
                .expect("original selected service")
            } else {
                Scheduler::with_environment(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                )
                .expect("original interpreted scheduler")
            };
            let activated = scheduler
                .activate_portable_module(module)
                .expect("original Send module publication");
            let function = scheduler.atom_table().intern("sendop").unwrap();
            let invocation = scheduler
                .prepare_selected_direct_entry(
                    function,
                    &[
                        erly_etf::Term::SmallInteger(SENDS),
                        erly_etf::Term::SmallInteger(0),
                    ],
                )
                .expect("original Send invocation");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, invocation)
                .expect("original Send process");
            assert!(scheduler.test_set_save_calls_depth(&pid, Some(8)));

            execution_word_invocation::observation::begin_term(source, entry_ip, 2);
            crate::execution_word_lowering::term_invocation::test_observation::begin();
            let gc_before = scheduler.vm_registries().gc_accounting.totals().0;
            let reductions_before = scheduler.vm_registries().runtime_metrics.reductions_total();
            for _ in 0..100 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == pid =>
                    {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            erly_etf::Term::Atom(Atom::known("ok"))
                        );
                        let reductions = scheduler
                            .vm_registries()
                            .runtime_metrics
                            .reductions_total()
                            .checked_sub(reductions_before)
                            .expect("runtime reduction counter is monotone");
                        let collections = scheduler.vm_registries().gc_accounting.totals().0;
                        assert_eq!(
                            collections, gc_before,
                            "the bounded Send source does not collect"
                        );
                        let calls = execution_word_invocation::observation::snapshot();
                        let operations = crate::execution_word_lowering::term_invocation::
                            test_observation::snapshot();
                        if native {
                            assert!(
                                calls.term_calls > 0,
                                "actual generated Send entry: {calls:?}"
                            );
                            assert!(
                                calls.term_returns > 0,
                                "actual generated Send return: {calls:?}"
                            );
                            assert_eq!(
                                operations.sends,
                                u64::from(SENDS),
                                "each original Send executes in selected code: {operations:?}"
                            );
                        }
                        return reductions;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("original Send function failed: {error:?}")
                    }
                    _ => {}
                }
            }
            panic!("original Send source must finish within the scheduler bound")
        };

        let interpreted = run(false);
        let native = run(true);
        assert_eq!(
            native, interpreted,
            "saved-call Send keeps the exact sender reduction total"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn term_heads_share_source_without_sharing_artifact_identity() {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("map_ops_test", &bifs);
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider.upgrade().expect("original service owner");
        for name in ["term_control", "assoc_guarded"] {
            let head = module
                .functions
                .iter()
                .find(|head| {
                    module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|atom| atom.as_str() == name)
                })
                .expect("existing real term head");
            let ip = *module
                .label_offsets
                .get(&head.entry)
                .expect("original head source");
            let waiter = pending(service.request_term_head(
                &module,
                ip,
                head.arity,
                &bifs,
                declaration(plan.limits()),
            ));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned, "{name}");
            drop(waiter);
            assert!(matches!(
                service.request_term_head(
                    &module,
                    ip,
                    head.arity,
                    &bifs,
                    declaration(plan.limits())
                ),
                NativeTextRequest::Owned
            ));
        }
        {
            let state = lock(&service.inner.state);
            assert_eq!(state.entries.iter().flatten().count(), 2);
            assert_eq!(state.occupied_term_entries, 2);
            assert_eq!(state.source_index.len(), 2);
            assert_eq!(state.artifact_index.len(), 2);
            let identities: Vec<_> = state
                .entries
                .iter()
                .flatten()
                .map(|entry| entry.identity)
                .collect();
            assert_eq!(identities[0].source, identities[1].source);
            assert_ne!(identities[0].canonical, identities[1].canonical);
        }
        service.close();
        await_closed(&service);
        assert!(
            lock(&service.inner.state)
                .entries
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(lock(&service.inner.state).occupied_term_entries, 0);
        drop(construction);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_term_call_ext_completes_effect_once_and_hands_off_once() {
        term_call_ext_completes_effect_once("start", "run");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_term_self_call_ext_inherits_owner_and_hands_off_once() {
        term_call_ext_completes_effect_once("start_self", "run_self");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn term_call_ext_completes_effect_once(start_name: &str, run_name: &str) {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let caller = lowered_fixture_module("term_call_ext_effect_probe", &bifs);
        let target = lowered_fixture_module("term_call_ext_effect_target", &bifs);
        let source = match caller.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let head = caller
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && caller
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == run_name)
            })
            .expect("real CallExt effect entry");
        let entry_ip = *caller
            .label_offsets
            .get(&head.entry)
            .expect("real CallExt effect entry offset");

        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider.upgrade().expect("original service owner");
        let waiter = pending(service.request_term_head(
            &caller,
            entry_ip,
            head.arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("original scheduler construction");
        scheduler
            .activate_portable_module(target)
            .expect("ordinary target publication");
        let activated_caller = scheduler
            .activate_portable_module(caller)
            .expect("selected caller publication");
        let run = scheduler
            .atom_table()
            .intern(start_name)
            .expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(run, &[])
            .expect("direct real-BEAM entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated_caller, entry)
            .expect("ordinary boot entry");

        execution_word_invocation::observation::begin_term(source, entry_ip, 2);
        crate::execution_word_lowering::term_invocation::test_observation::begin();
        let mut finished = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, reason, value) if owner == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    let atom = |name| Term::Atom(Atom::known(name));
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("CallExt result"),
                        atom("complete")
                    );
                    finished = true;
                    break;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real CallExt effect function raised: {error:?}")
                }
                _ => {}
            }
        }
        assert!(finished, "original scheduler step bound");

        let term = execution_word_invocation::observation::snapshot();
        assert_eq!(
            term.term_calls, 3,
            "caller enters, returns from its callee, then settles its put: {term:?}"
        );
        assert_eq!(term.term_pending, 1, "original caller put settlement");
        assert_eq!(term.term_returns, 1, "original caller returns from native");
        let operations =
            crate::execution_word_lowering::term_invocation::test_observation::snapshot();
        assert_eq!(
            operations.call_ext_completed, 1,
            "++/2 completed in generated control: {operations:?}"
        );
        assert_eq!(
            operations.call_ext_handoffs, 2,
            "callee entry and caller put each hand off once: {operations:?}"
        );
        assert_eq!(
            operations.call_ext_opcode_debits, 3,
            "append, external callee and caller put each charge their original source once"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_term_handoff_enters_direct_integer_in_same_slot() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let caller = lowered_fixture_module("term_to_integer_direct_probe", &bifs);
        let fib = lowered_fixture_module("fib", &bifs);
        let source = match fib.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real integer fixture source"),
        };
        let head = caller
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && caller
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run")
            })
            .expect("real term caller entry");
        let entry_ip = *caller
            .label_offsets
            .get(&head.entry)
            .expect("real term caller offset");

        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider.upgrade().expect("original native service owner");
        let term_waiter = pending(service.request_term_head(
            &caller,
            entry_ip,
            head.arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&term_waiter), NativeTextTerminal::Owned);
        drop(term_waiter);
        let integer_waiter =
            pending(service.request_module(&fib, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&integer_waiter), NativeTextTerminal::Owned);
        drop(integer_waiter);
        drop(service);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("original scheduler construction");
        scheduler
            .activate_portable_module(fib)
            .expect("generated integer target publication");
        let activated = scheduler
            .activate_portable_module(caller)
            .expect("selected term caller publication");
        let start = scheduler.atom_table().intern("start").expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(start, &[])
            .expect("ordinary boot entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original resident admission");

        execution_word_invocation::observation::begin(source, 256);
        crate::execution_word_lowering::term_invocation::test_observation::begin();
        let mut finished = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("integer result"),
                        erly_etf::Term::SmallInteger(21)
                    );
                    finished = true;
                    break;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("mixed term and integer call raised: {error:?}")
                }
                _ => {}
            }
        }
        assert!(
            finished,
            "mixed native handoff completes within the scheduler bound"
        );
        let integer = execution_word_invocation::observation::snapshot();
        let term = crate::execution_word_lowering::term_invocation::test_observation::snapshot();
        assert!(
            integer.calls > 0,
            "actual generated integer target: {integer:?}"
        );
        assert!(
            integer.scoped_entries > 0,
            "Direct enters the Dispatcher: {integer:?}"
        );
        assert_eq!(
            integer.exits[4], 0,
            "no invalid integer refusal: {integer:?}"
        );
        assert_eq!(
            term.call_ext_completed, 1,
            "append completes once: {term:?}"
        );
        assert!(
            term.call_ext_handoffs > 0,
            "term caller hands off once: {term:?}"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_term_loop_keeps_canonical_call_ext_in_one_invocation() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("callext_bif_loop", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real loop fixture source"),
        };
        let head = module
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run")
            })
            .expect("real self-tail loop head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("original self-tail loop entry");
        #[cfg(feature = "test-observability")]
        let append_boundary = {
            let offset = module
                .instructions
                .iter()
                .position(|instruction| {
                    matches!(instruction, dreamvm_ir::Instruction::CallExt { dest, .. }
                        if module.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                            && module.atom_image.get(dest.function).unwrap().as_str() == "++")
                })
                .expect("original append callsite");
            NativeBoundarySelector::new(
                SharedNativeDefinitionIdentity::new(
                    module.metadata.source_identity,
                    NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::Entry),
                ),
                NativeSourceLocation::BeamInstruction {
                    offset: offset as u64,
                },
                "erlang",
                "++",
                2,
            )
        };

        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider.upgrade().expect("original service owner");
        let waiter = pending(service.request_term_head(
            &module,
            entry_ip,
            head.arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("original scheduler construction");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original loop publication");
        let call_run = scheduler
            .atom_table()
            .intern("call_run")
            .expect("call_run atom");
        let accumulator = Term::List {
            elements: vec![Term::Atom(Atom::known("seed"))],
            tail: Box::new(Term::Nil),
        };
        let entry = scheduler
            .prepare_selected_direct_entry(
                call_run.clone(),
                &[Term::Integer(3), accumulator.clone()],
            )
            .expect("real local wrapper entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(Arc::clone(&activated), entry)
            .expect("ordinary boot entry");

        execution_word_invocation::observation::begin_term(source, entry_ip, 2);
        crate::execution_word_lowering::term_invocation::test_observation::begin();
        let mut finished = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, reason, value) if owner == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("loop result"),
                        accumulator
                    );
                    finished = true;
                    break;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real CallExt loop raised: {error:?}")
                }
                _ => {}
            }
        }
        assert!(finished, "original scheduler step bound");

        let term = execution_word_invocation::observation::snapshot();
        let operations =
            crate::execution_word_lowering::term_invocation::test_observation::snapshot();
        assert_eq!(
            term.term_calls, 1,
            "self-tail backedges stay in the original generated invocation: {term:?}; operations: {operations:?}"
        );
        assert_eq!(
            operations.call_ext_completed, 3,
            "each loop body runs its original ++/2 CallExt once: {operations:?}"
        );
        assert_eq!(
            operations.call_ext_handoffs, 0,
            "the synchronous append result remains in the same invocation: {operations:?}"
        );
        assert_eq!(
            operations.call_ext_opcode_debits, 3,
            "each emitted ++/2 CallExt charges its source once"
        );
        assert!(
            operations.dispatcher_operations_completed > 0,
            "guards, GcBif2, frame operations and the sealed tail edge use the canonical dispatcher: {operations:?}"
        );
        assert_eq!(
            operations.dispatcher_operation_handoffs, 0,
            "the loop body does not escape between same-function iterations: {operations:?}"
        );

        // The same constant-size list loop must release its actual native
        // quantum before completing. Admit a sibling only after that cut.
        let iterations = 4096;
        let long_entry = scheduler
            .prepare_selected_direct_entry(
                call_run.clone(),
                &[Term::Integer(iterations), accumulator.clone()],
            )
            .expect("original long loop entry");
        let long_pid = scheduler
            .try_spawn_activated_boot_driver(Arc::clone(&activated), long_entry)
            .expect("original long loop owner");
        #[cfg(feature = "test-observability")]
        let append_probe =
            NativeBoundaryProbe::install(append_boundary).expect("exact original append observer");
        execution_word_invocation::observation::begin_term(source, entry_ip, 2);
        crate::execution_word_lowering::term_invocation::test_observation::begin();
        let mut yielded = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Yielded(owner) if owner == long_pid => {
                    let term = execution_word_invocation::observation::snapshot();
                    let operations =
                        crate::execution_word_lowering::term_invocation::test_observation::snapshot(
                        );
                    assert!(
                        term.term_calls > 0,
                        "native entry precedes the cut: {term:?}"
                    );
                    assert_eq!(term.term_returns, 0);
                    assert!(operations.call_ext_completed > 0);
                    assert!(operations.call_ext_completed < iterations as u64);
                    yielded = true;
                    break;
                }
                RunResult::Exited(owner, _, _) if owner == long_pid => {
                    panic!("long loop completes before releasing its native quantum")
                }
                RunResult::Exception(owner, error) if owner == long_pid => {
                    panic!("long loop budget cut raises: {error:?}")
                }
                _ => {}
            }
        }
        assert!(
            yielded,
            "real native loop reaches the original scheduler cut"
        );
        let sibling_result = Term::Atom(Atom::known("sibling"));
        let sibling_entry = scheduler
            .prepare_selected_direct_entry(
                call_run.clone(),
                &[Term::Integer(0), sibling_result.clone()],
            )
            .expect("original sibling entry");
        let sibling_pid = scheduler
            .try_spawn_activated_boot_driver(Arc::clone(&activated), sibling_entry)
            .expect("independently runnable sibling");
        let mut sibling_finished = false;
        let mut long_finished = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, result)
                    if owner == sibling_pid =>
                {
                    assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), sibling_result);
                    sibling_finished = true;
                }
                RunResult::Exited(owner, SchedulerExitReason::Normal, result)
                    if owner == long_pid =>
                {
                    assert!(
                        sibling_finished,
                        "sibling progresses before native work completes"
                    );
                    assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), accumulator);
                    long_finished = true;
                    break;
                }
                RunResult::Exception(owner, error) if owner == long_pid || owner == sibling_pid => {
                    panic!("native loop or sibling raises: {error:?}")
                }
                _ => {}
            }
        }
        assert!(long_finished, "original native loop resumes to completion");
        let operations =
            crate::execution_word_lowering::term_invocation::test_observation::snapshot();
        assert!(
            operations.call_ext_paid_yields > 0,
            "actual charged CallExt budget cut"
        );
        assert_eq!(
            operations.call_ext_completed + operations.call_ext_paid_yields,
            iterations as u64,
            "native completions and ordinary paid replays remain distinct: {operations:?}"
        );
        assert_eq!(
            operations.call_ext_opcode_debits + operations.call_ext_paid_yield_debits,
            iterations as u64,
            "each original call carries one debit across its actual budget cut"
        );
        assert_eq!(operations.call_ext_handoffs, 0);
        #[cfg(feature = "test-observability")]
        {
            assert_eq!(
                append_probe.snapshot().interpreter_callsite_hits,
                iterations as u64
            );
            drop(append_probe);
        }

        let bad_entry = scheduler
            .prepare_selected_direct_entry(
                call_run,
                &[Term::Atom(Atom::known("not_an_integer")), accumulator],
            )
            .expect("real guard-failure entry");
        let bad_pid = scheduler
            .try_spawn_activated_boot_driver(activated, bad_entry)
            .expect("ordinary guard-failure boot entry");
        execution_word_invocation::observation::begin_term(source, entry_ip, 2);
        crate::execution_word_lowering::term_invocation::test_observation::begin();
        let mut guard_failed = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Abnormal(reason), _)
                    if owner == bad_pid =>
                {
                    let reason = dreamvm_etf::owned_to_etf(reason).expect("guard failure reason");
                    let Term::Tuple(fields) = &reason else {
                        panic!("function_clause reason shape")
                    };
                    assert_eq!(
                        fields.first(),
                        Some(&Term::Atom(Atom::known("function_clause")))
                    );
                    guard_failed = true;
                    break;
                }
                RunResult::Exception(owner, error) if owner == bad_pid => {
                    let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = error
                    else {
                        panic!("real guard failure terminal: {error:?}")
                    };
                    let (_, _, reason, _) = exception.into_parts();
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(reason).expect("guard failure reason"),
                        Term::Atom(Atom::known("function_clause"))
                    );
                    guard_failed = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(
            guard_failed,
            "ordinary guard failure reaches function_clause"
        );
        let term = execution_word_invocation::observation::snapshot();
        assert_eq!(
            term.term_calls, 1,
            "native guard attempt retains one original invocation: {term:?}"
        );
        let operations =
            crate::execution_word_lowering::term_invocation::test_observation::snapshot();
        assert!(
            operations.dispatcher_operation_handoffs > 0,
            "the exact out-of-plan guard failure hands off once: {operations:?}"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn ordinary_unpaid_tail_escape_executes_original_source_once() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
        let bifs = dreamvm::build_bif_table();
        let paths = otp.ebin_dirs().unwrap();
        let gen_path = paths
            .iter()
            .map(|path| path.join("gen.beam"))
            .find(|path| path.is_file())
            .expect("pinned gen module");
        let repr = parse_beam(&std::fs::read(gen_path).unwrap()).unwrap();
        let gen_module = lower(&repr, &bifs).unwrap();
        let function = gen_module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && gen_module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "call")
            })
            .unwrap();
        let entry = *gen_module.label_offsets.get(&function.entry).unwrap();
        let BeamSourceIdentity::RawBeam(source) = gen_module.metadata.source_identity else {
            panic!("pinned raw module")
        };
        let identity = RuntimeIdentity {
            otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
            runtime_profile: "minimal".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: Fingerprint::new(*bifs.abi_fingerprint().unwrap().as_bytes()),
        };
        let mut vm = dreamvm::Vm::new();
        vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths));
        vm.configure_native_code_service(
            VmNativeTextPlanExpectation::new(identity, BTreeSet::new()).bind_runtime(
                dreamvm_interp::pinned_otp_version(),
                "minimal",
                BTreeMap::new(),
            ),
            crate::runtime_native_code_service_factory(),
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let mut scheduler = vm.build_persistent_scheduler().unwrap();
        scheduler
            .activate_portable_module(lowered_fixture_module("g1_counter", &bifs))
            .unwrap();
        let driver = scheduler
            .activate_portable_module(lowered_fixture_module("ping_pong_bench", &bifs))
            .unwrap();
        let run = scheduler.atom_table().intern("run").unwrap();
        let invocation = scheduler
            .prepare_selected_direct_entry(run, &[erly_etf::Term::Integer(5000)])
            .unwrap();
        let pid = scheduler
            .try_spawn_activated_boot_driver(driver, invocation)
            .unwrap();
        execution_word_invocation::observation::begin_term(source, entry, 3);
        let result = scheduler.run_entry(&pid).unwrap();
        assert_eq!(
            dreamvm_etf::owned_to_etf(result).unwrap(),
            erly_etf::Term::Integer(5000)
        );
        let calls = execution_word_invocation::observation::snapshot();
        assert!(
            calls.term_calls > 0,
            "actual ordinary cold worker admits the unpaid wrapper: {calls:?}"
        );
        assert_eq!(
            calls.term_returns, 0,
            "wrapper escapes before its original tail call"
        );
    }

    #[cfg(feature = "scoped-term-control-jit")]
    static OWNED_REENTRY_ENTERED: AtomicUsize = AtomicUsize::new(0);
    #[cfg(feature = "scoped-term-control-jit")]
    static OWNED_REENTRY_RESUMED: AtomicUsize = AtomicUsize::new(0);

    #[cfg(feature = "scoped-term-control-jit")]
    #[dreamvm_bif_macro::bif(
        module = "native_gen_server_transaction",
        name = "owned_reentry",
        arity = 0,
        cost = 1,
        wants_process = true
    )]
    fn transaction_owned_reentry<'call>(
        _caller: &dreamvm_term::Pid,
        call: &mut dreamvm_bif_traits::NativeCall<'call>,
        args: dreamvm_bif_traits::BifArgs<'call>,
        process: &mut dreamvm_process::ProcessBifContext<'_>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        OWNED_REENTRY_ENTERED.fetch_add(1, Ordering::SeqCst);
        let thread = std::thread::current().id();
        process
            .apply(
                call,
                args,
                Atom::known("native_gen_server_transaction"),
                Atom::known("reentry_child"),
                vec![],
                move |result| {
                    assert_eq!(std::thread::current().id(), thread);
                    OWNED_REENTRY_RESUMED.fetch_add(1, Ordering::SeqCst);
                    dreamvm_error::resume::return_owned(
                        result.expect("original BEAM child returns"),
                    )
                },
            )
            .expect("one owned child uses the original process callback")
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_gen_server_transaction_returns_after_native_effects() {
        #[cfg(feature = "scoped-transaction-jit")]
        use crate::execution_word_lowering::term_invocation::transaction_observation;
        use linked_rustler_consumer as _;

        struct TransactionFactory {
            module: Arc<DreamModule>,
            bifs: Arc<BifTable>,
            entry: usize,
            builds: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl dreamvm_sched::SelectedNativeServiceBackendFactory for TransactionFactory {
            fn build(
                &self,
                plan: VmNativeTextPlan,
            ) -> dreamvm_sched::SelectedNativeServiceConstruction {
                self.builds
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let head = self
                    .module
                    .function_at_ip(self.entry)
                    .expect("original callback");
                dreamvm_native_statepoint::prepare_term_control_plan(&self.module, head)
                    .expect("original callback must retain native admission");
                let limits = plan.limits();
                let (construction, provider) = execution_word_invocation::build_selected(plan);
                let service = provider.upgrade().expect("original service");
                let waiter = pending(service.request_term_head(
                    &self.module,
                    self.entry,
                    3,
                    &self.bifs,
                    declaration(limits),
                ));
                assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
                construction
            }
        }

        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let bifs = Arc::new(dreamvm::build_bif_table());
        for (native, function_name) in [
            (false, "load_and_run"),
            (true, "load_and_run"),
            (false, "load_and_run_reentry"),
            (true, "load_and_run_reentry"),
            (true, "load_and_repeat_reentry"),
            (false, "load_and_run_traced"),
            (true, "load_and_run_traced"),
            (false, "load_and_run_trace_takeover"),
            (true, "load_and_run_trace_takeover"),
            (false, "load_and_run_resource"),
            (true, "load_and_run_resource"),
            (true, "load_and_run_resource_refused"),
            (false, "load_and_run_killed"),
            (true, "load_and_run_killed"),
            (false, "load_and_run_limited"),
            (true, "load_and_run_limited"),
            (false, "load_and_run_reloaded"),
            (true, "load_and_run_reloaded"),
            (false, "load_and_repeat"),
            (true, "load_and_repeat"),
            (false, "retained_ping_pong"),
            (true, "retained_ping_pong"),
        ] {
            let cold_reentry = function_name == "load_and_repeat_reentry";
            let reentry = function_name == "load_and_run_reentry" || cold_reentry;
            if reentry {
                OWNED_REENTRY_ENTERED.store(0, Ordering::SeqCst);
                OWNED_REENTRY_RESUMED.store(0, Ordering::SeqCst);
            }
            let refused = function_name == "load_and_run_resource_refused";
            let retained = function_name == "retained_ping_pong";
            let ordinary = function_name == "load_and_repeat" || retained;
            let module = lowered_fixture_module(
                if retained {
                    "g1_counter"
                } else {
                    "native_gen_server_transaction"
                },
                &bifs,
            );
            let head = module
                .functions
                .iter()
                .find(|head| {
                    head.arity == 3
                        && module
                            .atom_image
                            .get(head.name)
                            .is_some_and(|name| name.as_str() == "handle_call")
                })
                .expect("actual callback");
            let entry = *module
                .label_offsets
                .get(&head.entry)
                .expect("callback label");
            let source = match module.metadata.source_identity {
                BeamSourceIdentity::RawBeam(source) => source,
                _ => panic!("real source"),
            };
            #[cfg(feature = "scoped-transaction-jit")]
            let callback_plan = (native && (ordinary || cold_reentry)).then(|| {
                transaction_observation::clear();
                *dreamvm_native_statepoint::prepare_transaction_plan(&module, head)
                    .expect("real callback transaction plan")
                    .fingerprint()
            });
            let refused_source = refused.then(|| {
                let plan = dreamvm_native_statepoint::prepare_term_control_plan(&module, head)
                    .expect("real callback plan");
                plan.sites()
                    .iter()
                    .find_map(|site| {
                        let dreamvm_ir::Instruction::CallExt { dest, .. } =
                            &module.instructions[site.source.offset.index()]
                        else {
                            return None;
                        };
                        if module.atom_image.get(dest.module).unwrap().as_str() != "erlang"
                            || module.atom_image.get(dest.function).unwrap().as_str() != "put"
                        {
                            return None;
                        }
                        // Select the original transaction-count write, rather than
                        // an earlier dictionary setup in another callback clause.
                        let original_key = module.instructions[..site.source.offset.index()]
                            .iter()
                            .rev()
                            .take_while(|instruction| matches!(instruction,
                                dreamvm_ir::Instruction::Move { .. }
                                    | dreamvm_ir::Instruction::Line { .. }
                                    | dreamvm_ir::Instruction::DebugLine { .. }
                            ))
                            .find_map(|instruction| match instruction {
                                dreamvm_ir::Instruction::Move {
                                    src,
                                    dst: dreamvm_ir::Register::X(0),
                                } => Some(matches!(src,
                                    dreamvm_ir::Operand::Literal(value)
                                        if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(atom)
                                            if module.atom(*atom).is_some_and(|name|
                                                name.as_str() == "native_transaction_count"))
                                )),
                                _ => None,
                            })
                            .unwrap_or(false);
                        original_key.then_some(site.source)
                    })
                    .expect("original dictionary write after collection and linked callback")
            });

            let expected = dreamvm_native_code::RuntimeIdentity {
                otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
                runtime_profile: "minimal".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
                bif_abi: dreamvm_native_code::Fingerprint::new(
                    *bifs.abi_fingerprint().unwrap().as_bytes(),
                ),
            };
            let input =
                dreamvm_native_code::VmNativeTextPlanExpectation::new(expected, BTreeSet::new())
                    .bind_runtime(
                        dreamvm_interp::pinned_otp_version(),
                        "minimal",
                        BTreeMap::new(),
                    );
            let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut vm = dreamvm::Vm::new();
            vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(
                otp.ebin_dirs().unwrap(),
            ));
            if native && (ordinary || cold_reentry) {
                vm.configure_native_code_service(
                    input,
                    crate::runtime_native_code_service_factory(),
                );
            } else if native {
                vm.configure_native_code_service(
                    input,
                    dreamvm_sched::SelectedNativeServiceFactory::new(TransactionFactory {
                        module: Arc::clone(&module),
                        bifs: Arc::clone(&bifs),
                        entry,
                        builds: Arc::clone(&builds),
                    }),
                );
            }
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let mut scheduler = vm
                .build_persistent_scheduler()
                .expect("actual original scheduler");
            assert_eq!(
                builds.load(std::sync::atomic::Ordering::Relaxed),
                usize::from(native && !ordinary && !cold_reentry),
                "only the prebuilt control assembles through its custom factory"
            );
            let activated = scheduler
                .activate_portable_module(Arc::clone(&module))
                .expect("actual callback module");
            let activated = if retained {
                scheduler
                    .activate_portable_module(lowered_fixture_module("ping_pong_bench", &bifs))
                    .expect("unchanged retained driver")
            } else {
                activated
            };
            let function = scheduler
                .atom_table()
                .intern(if retained {
                    "run"
                } else if refused {
                    "load_and_run_resource"
                } else {
                    function_name
                })
                .unwrap();
            execution_word_invocation::observation::begin_term(source, entry, 3);
            crate::execution_word_lowering::term_invocation::test_observation::begin();
            let limited = function_name == "load_and_run_limited";
            let payload = erly_etf::Term::Tuple(vec![
                erly_etf::Term::List {
                    elements: (0..if limited { 64 } else { 4096 })
                        .map(|value| match u8::try_from(value) {
                            Ok(byte) => erly_etf::Term::SmallInteger(byte),
                            Err(_) => erly_etf::Term::Integer(value),
                        })
                        .collect(),
                    tail: Box::new(erly_etf::Term::Nil),
                },
                erly_etf::Term::Binary(vec![0x5a; if limited { 400000 } else { 192 }]),
            ]);
            let reloaded = function_name == "load_and_run_reloaded";
            let trace_takeover = function_name == "load_and_run_trace_takeover";
            let mut arguments = vec![
                erly_etf::Term::Binary(
                    include_bytes!(
                        "../../dreamvm-test-fixtures/fixtures/linked_rustler_probe.beam"
                    )
                    .to_vec(),
                ),
                payload.clone(),
            ];
            if reloaded {
                arguments.insert(
                    1,
                    erly_etf::Term::Binary(
                        dreamvm_test_fixtures::fixture_bytes("native_gen_server_transaction")
                            .to_vec(),
                    ),
                );
            }
            if retained {
                arguments = vec![erly_etf::Term::Integer(5000)];
            } else if ordinary || cold_reentry {
                arguments.push(erly_etf::Term::SmallInteger(32));
            }
            let invocation = scheduler
                .prepare_selected_direct_entry(function, &arguments)
                .expect("actual original argument import");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, invocation)
                .expect("actual original entry");
            let (result, did_refuse) = match refused_source {
                Some(source) => {
                    #[expect(
                        clippy::result_large_err,
                        reason = "preserve the original move-only interpreter outcome through the fault scope"
                    )]
                    let run = || scheduler.run_entry(&pid);
                    dreamvm_interp::with_native_scoped_caller_admission_refusal(source, run)
                }
                None => (scheduler.run_entry(&pid), false),
            };
            assert_eq!(did_refuse, refused, "exact allocation boundary reached");
            let result = result.unwrap_or_else(|error| {
                if let dreamvm_sched::SchedulerEntryError::Interpreter(
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                ) = error
                {
                    let (_, _, reason, stack) = exception.into_parts();
                    panic!(
                        "{function_name}, native={native}: {:?}, {:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stack)
                    );
                }
                panic!("{function_name}, native={native}: {error:?}")
            });
            let externally_killed = function_name == "load_and_run_killed";
            let killed = externally_killed || limited;
            let expected = if retained {
                erly_etf::Term::Integer(5000)
            } else if ordinary || cold_reentry {
                erly_etf::Term::SmallInteger(32)
            } else if killed {
                erly_etf::Term::Tuple(vec![erly_etf::Term::Atom(Atom::known("killed")), payload])
            } else {
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::SmallInteger(0),
                    erly_etf::Term::SmallInteger(1),
                    payload,
                ])
            };
            assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), expected);
            let calls = execution_word_invocation::observation::snapshot();
            let effects =
                crate::execution_word_lowering::term_invocation::test_observation::snapshot();
            if reentry {
                let expected = if cold_reentry { 32 } else { 1 };
                assert_eq!(OWNED_REENTRY_ENTERED.load(Ordering::SeqCst), expected);
                assert_eq!(OWNED_REENTRY_RESUMED.load(Ordering::SeqCst), expected);
            }
            if !native || function_name == "load_and_run_traced" {
                // Canonical call tracing deliberately excludes native entry.
                // The real fixture checks both call and return events before
                // its ordinary interpreter suffix can complete.
                assert_eq!(calls.term_calls, 0, "{function_name}: interpreter route");
                continue;
            }
            #[cfg(feature = "scoped-transaction-jit")]
            if let Some(plan) = callback_plan {
                let counts = transaction_observation::snapshot();
                let callback = counts.get(&plan).copied().unwrap_or_default();
                // Transaction control can take over individual operations
                // while the rest of this callback runs through other paths.
                // Check a completed callback effect for the transaction
                // workload and a completed return for the retained counter.
                let completed = if retained {
                    callback.returns > 0
                } else if cold_reentry {
                    callback.returns > 0 && callback.removed_messages > 0
                } else {
                    callback.removed_messages > 0
                };
                if completed {
                    continue;
                }
            }
            assert!(
                calls.term_calls > 0,
                "{function_name}: actual callback enters native: {calls:?}"
            );
            if function_name == "load_and_run" {
                assert!(
                    calls.term_pending > 0,
                    "intentional receive and GC leave native through a pending receipt: {calls:?}"
                );
            }
            if reentry {
                if cold_reentry {
                    assert!(
                        calls.term_returns > 0 && calls.term_returns <= 32,
                        "ordinary cold admission reaches original native callback returns: {calls:?}"
                    );
                    assert!(
                        calls.term_pending > 0 && calls.resumes > 0,
                        "original native callback suspends and reenters: {calls:?}"
                    );
                } else {
                    assert_eq!(
                        calls.term_returns, 1,
                        "original native callback returns once"
                    );
                }
                continue;
            }
            if retained {
                assert!(
                    calls.term_returns > 0,
                    "ordinary retained callback returns native: {calls:?}"
                );
                assert!(calls.term_returns <= 5001);
                continue;
            }
            if ordinary {
                assert!(
                    calls.term_returns > 0,
                    "ordinary cold worker reaches native return"
                );
                assert_eq!(effects.call_ext_opcode_debits, 4 * calls.term_returns);
                assert_eq!(effects.sends, 2 * calls.term_returns);
                assert_eq!(effects.removed_messages, 2 * calls.term_returns);
                continue;
            }
            assert_eq!(
                calls.term_returns,
                u64::from(!killed && !reloaded && !trace_takeover && !refused),
                "only the returning callback suffix returns from native: {calls:?}"
            );
            assert_eq!(
                effects.call_ext_completed + effects.call_ext_handoffs,
                if externally_killed || reloaded || trace_takeover {
                    0
                } else if limited {
                    1
                } else {
                    4 - u64::from(refused)
                },
                "each original returning call executes once: {effects:?}"
            );
            if limited {
                // max_heap_size can enforce its cap before the explicit
                // garbage_collect call is reached.
                assert_eq!(effects.call_ext_completed, 0, "{effects:?}");
                assert_eq!(effects.call_ext_handoffs, 1, "{effects:?}");
            }
            assert_eq!(
                effects.call_ext_opcode_debits,
                if externally_killed || reloaded || trace_takeover {
                    0
                } else if limited {
                    1
                } else {
                    4 - u64::from(refused)
                },
                "one original debit per returning call: {effects:?}"
            );
            assert_eq!(effects.sends, 2, "both original native sends: {effects:?}");
            assert!(
                effects.receive_waits > 0,
                "original native receive suspends: {effects:?}"
            );
            assert_eq!(
                effects.removed_messages,
                if externally_killed || reloaded || trace_takeover {
                    1
                } else {
                    2
                },
                "each selected mailbox message commits once: {effects:?}"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_term_control_preserves_compound_return_and_guard_failure() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;
        let atom = |name| Term::Atom(erly_symbols::Atom::known(name));
        let key = atom("key");
        // This is the existing pinned map-update oracle's long compound key.
        // Separate equal inputs exercise the original semantic service path;
        // the observed escape is required, with no fabricated heap capacity.
        let compound_key = || {
            Term::Tuple(vec![
                atom("resident_key"),
                Term::Map(
                    (0..4096)
                        .map(|value| (Term::Integer(value), Term::Integer(value * 3)))
                        .collect(),
                ),
                Term::Binary(vec![0x5a; 192]),
            ])
        };
        for (input, key, expected, require_pending) in [
            (
                Term::Map(vec![(
                    key.clone(),
                    Term::Tuple(vec![atom("type"), Term::SmallInteger(41)]),
                )]),
                key.clone(),
                Some(Term::Tuple(vec![
                    Term::Tuple(vec![atom("updated"), Term::SmallInteger(41)]),
                    Term::SmallInteger(1),
                    atom("true"),
                ])),
                false,
            ),
            (
                Term::Map(vec![]),
                key.clone(),
                Some(Term::Tuple(vec![
                    Term::Tuple(vec![atom("inserted"), atom("none")]),
                    Term::SmallInteger(1),
                    atom("true"),
                ])),
                false,
            ),
            (
                Term::Map(vec![(
                    compound_key(),
                    Term::Tuple(vec![atom("type"), Term::SmallInteger(47)]),
                )]),
                compound_key(),
                Some(Term::Tuple(vec![
                    Term::Tuple(vec![atom("updated"), Term::SmallInteger(47)]),
                    Term::SmallInteger(1),
                    atom("true"),
                ])),
                true,
            ),
            (atom("not_map"), key.clone(), None, false),
        ] {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let plan = production_plan(&bifs);
            let module = lowered_fixture_module("map_ops_test", &bifs);
            let source = match module.metadata.source_identity {
                BeamSourceIdentity::RawBeam(source) => source,
                _ => panic!("real fixture source"),
            };
            let (construction, provider) =
                execution_word_invocation::build_selected((*plan).clone());
            let service = provider.upgrade().expect("original service owner");
            let head = module
                .functions
                .iter()
                .find(|head| {
                    head.arity == 2
                        && module
                            .atom_image
                            .get(head.name)
                            .is_some_and(|name| name.as_str() == "term_control")
                })
                .expect("original term-control head");
            let entry_ip = *module
                .label_offsets
                .get(&head.entry)
                .expect("original head entry");
            let waiter = pending(service.request_term_head(
                &module,
                entry_ip,
                head.arity,
                &bifs,
                declaration(plan.limits()),
            ));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
            drop(service);
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("original scheduler construction");
            let activated = scheduler
                .activate_portable_module(module)
                .expect("original callable publication");
            let function = scheduler
                .atom_table()
                .intern("term_control_replay")
                .expect("entry atom");
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[input, key.clone()])
                .expect("original direct entry");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .expect("ordinary boot entry");
            execution_word_invocation::observation::begin_term(source, entry_ip, 2);
            let mut finished = false;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, reason, value) if owner == pid => {
                        if let Some(expected) = &expected {
                            assert!(matches!(reason, SchedulerExitReason::Normal));
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(value).expect("original compound result"),
                                *expected
                            );
                        } else {
                            let SchedulerExitReason::Abnormal(reason) = reason else {
                                panic!("original function_clause terminal")
                            };
                            let reason =
                                dreamvm_etf::owned_to_etf(reason).expect("original reason");
                            let Term::Tuple(fields) = &reason else {
                                panic!("original exception shape")
                            };
                            assert_eq!(fields.first(), Some(&atom("function_clause")));
                        }
                        finished = true;
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        assert!(expected.is_none(), "compound call raised {error:?}");
                        let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                            error
                        else {
                            panic!("original owned exception: {error:?}")
                        };
                        let (_, _, reason, _) = exception.into_parts();
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).expect("original exception reason"),
                            atom("function_clause")
                        );
                        finished = true;
                        break;
                    }
                    _ => {}
                }
            }
            assert!(finished, "original scheduler step bound");
            let counts = execution_word_invocation::observation::snapshot();
            assert!(
                counts.term_calls > 0,
                "actual generated term invocation: {counts:?}"
            );
            if require_pending {
                assert!(
                    counts.term_pending > 0,
                    "exact generated head escaped to original Task settlement: {counts:?}"
                );
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_generated_external_caller_resumes_after_normal_return() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let big = |value: i64| {
            erly_etf::Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: (value as u64).to_le_bytes().to_vec(),
            })
        };
        for (caller_name, _function_name, args, expected, overflow, unwind) in [
            (
                "jit_callext_native_a",
                "hot",
                vec![erly_etf::Term::Integer(7)],
                Some(erly_etf::Term::SmallInteger(17)),
                false,
                false,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![big(dreamvm_term::fixnum::FIXNUM_MAX - 5)],
                Some(big(dreamvm_term::fixnum::FIXNUM_MAX + 5)),
                true,
                false,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![erly_etf::Term::Atom(erly_symbols::Atom::known(
                    "not_integer",
                ))],
                None,
                false,
                false,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![erly_etf::Term::Integer(7)],
                None,
                false,
                true,
            ),
        ] {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let plan = production_plan(&bifs);
            let callee = lowered_fixture_module("jit_callext_b", &bifs);
            let throwing_callee = unwind.then(|| lowered_fixture_module("jit_callext_b_v2", &bifs));
            let caller = lowered_fixture_module(caller_name, &bifs);
            let driver = lowered_fixture_module("jit_callext_native_drv", &bifs);
            let source = match caller.metadata.source_identity {
                BeamSourceIdentity::RawBeam(source) => source,
                _ => panic!("real fixture source"),
            };
            let (construction, provider) =
                execution_word_invocation::build_selected((*plan).clone());
            let service = provider.upgrade().expect("original service owner");
            assert!(matches!(
                service.request_module(&callee, &bifs, declaration(plan.limits())),
                NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
            ));
            let caller_waiter =
                pending(service.request_module(&caller, &bifs, declaration(plan.limits())));
            assert_eq!(await_terminal(&caller_waiter), NativeTextTerminal::Owned);
            drop(caller_waiter);
            drop(service);
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("qualified real scheduler");
            scheduler
                .activate_portable_module(callee)
                .expect("original callee publication");
            if let Some(throwing_callee) = throwing_callee {
                scheduler
                    .activate_portable_module(throwing_callee)
                    .expect("canonical throwing callee generation publication");
            }
            scheduler
                .activate_portable_module(caller)
                .expect("original caller publication");
            let activated = scheduler
                .activate_portable_module(driver)
                .expect("ordinary incoming call driver");
            let function = scheduler.atom_table().intern("entry").expect("entry atom");
            let entry = scheduler
                .prepare_selected_direct_entry(function, &args)
                .expect("original direct entry");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .expect("ordinary entry");
            execution_word_invocation::observation::begin(source, 256);
            let mut finished = false;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, reason, value) if owner == pid => {
                        if let Some(expected) = &expected {
                            assert!(matches!(reason, SchedulerExitReason::Normal));
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(value).expect("original result"),
                                *expected
                            );
                            let counts = execution_word_invocation::observation::snapshot();
                            assert!(
                                counts.calls > 0,
                                "actual generated caller invocation: {counts:?}"
                            );
                            assert!(
                                counts.resumes >= if overflow { 1 } else { 3 },
                                "actual generated caller return resumes: {counts:?}"
                            );
                            assert!(
                                counts.exits[3] >= if overflow { 1 } else { 4 },
                                "normal and final tail external handoffs: {counts:?}"
                            );
                            assert_eq!(counts.exits[4], 0, "no invalid generated refusal");
                            if overflow {
                                assert!(counts.exits[3] > 0, "actual overflow deopt: {counts:?}");
                            }
                        } else {
                            let SchedulerExitReason::Abnormal(reason) = reason else {
                                panic!("ordinary external callee must raise");
                            };
                            let reason =
                                dreamvm_etf::owned_to_etf(reason).expect("original exception");
                            let erly_etf::Term::Tuple(ref fields) = reason else {
                                panic!("ordinary callee exception reason shape");
                            };
                            assert_eq!(
                                fields.first(),
                                Some(&erly_etf::Term::Atom(erly_symbols::Atom::known(
                                    if unwind {
                                        "parked_caller"
                                    } else {
                                        "function_clause"
                                    }
                                )))
                            );
                            if unwind {
                                let counts = execution_word_invocation::observation::snapshot();
                                assert!(
                                    counts.calls > 0,
                                    "actual generated caller before exception: {counts:?}"
                                );
                                assert!(
                                    counts.exits[3] > 0,
                                    "actual external publication before exception: {counts:?}"
                                );
                                assert_eq!(
                                    counts.resumes, 0,
                                    "exception must retire rather than resume caller"
                                );
                                assert_eq!(
                                    counts.exits[4], 0,
                                    "no generated refusal substituted for unwind"
                                );
                            }
                        }
                        finished = true;
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                            error
                        else {
                            panic!("ordinary callee has an owned exception terminal: {error:?}");
                        };
                        let (_, _, reason, stacktrace) = exception.into_parts();
                        let reason =
                            dreamvm_etf::owned_to_etf(reason).expect("original exception reason");
                        assert!(
                            expected.is_none(),
                            "external caller raised {reason:?}; counts={:?}",
                            execution_word_invocation::observation::snapshot()
                        );
                        assert_eq!(
                            reason,
                            erly_etf::Term::Atom(erly_symbols::Atom::known(if unwind {
                                "parked_caller"
                            } else {
                                "function_clause"
                            }))
                        );
                        assert!(matches!(
                            dreamvm_etf::owned_to_etf(stacktrace).expect("original stacktrace"),
                            erly_etf::Term::List { .. }
                        ));
                        if unwind {
                            let counts = execution_word_invocation::observation::snapshot();
                            assert!(counts.calls > 0, "actual caller before unwind: {counts:?}");
                            assert!(
                                counts.exits[3] > 0,
                                "actual external publication: {counts:?}"
                            );
                            assert_eq!(counts.resumes, 0, "unwind retires caller control");
                            assert_eq!(counts.exits[4], 0, "unwind is not generated refusal");
                        }
                        finished = true;
                        break;
                    }
                    _ => {}
                }
            }
            assert!(
                finished,
                "external caller exceeded original scheduler step bound"
            );
            let service = provider.upgrade().expect("original live service");
            let binding_witnesses: Vec<_> = lock(&service.inner.state)
                .bindings
                .iter()
                .filter_map(|slot| match slot {
                    BindingSlot::Owned(binding) => Some(Arc::downgrade(binding)),
                    _ => None,
                })
                .collect();
            if expected.is_some() || unwind {
                assert!(
                    !binding_witnesses.is_empty(),
                    "actual selected binding admission"
                );
            } else {
                // Atoms are valid rooted execution words. The generated guard
                // must hand this input back to bytecode before arithmetic;
                // source binding admission precedes that operand check.
                let counts = execution_word_invocation::observation::snapshot();
                assert_eq!(counts.calls, 1, "actual guard invocation: {counts:?}");
                assert_eq!(counts.resumes, 0, "guard refusal cannot resume: {counts:?}");
                assert_eq!(
                    counts.exits,
                    [0, 0, 0, 1, 0],
                    "ordinary guard deopt: {counts:?}"
                );
            }
            service.close();
            await_closed(&service);
            assert!(
                binding_witnesses
                    .iter()
                    .all(|binding| binding.upgrade().is_none()),
                "terminal caller retained an invocation binding after directory close"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_external_call_resolves_the_pid_route_a_bounded_number_of_times() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
        // Route resolutions allowed for one generated external call, taken as
        // the difference between a short and a long run of the same loop.
        const MAX_ROUTE_RESOLUTIONS_PER_EXTERNAL_CALL: f64 = 2.0;
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let callee = lowered_fixture_module("jit_callext_b", &bifs);
        let caller = lowered_fixture_module("jit_callext_native_a", &bifs);
        let source = match caller.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let driver = lowered_fixture_module("jit_callext_native_drv", &bifs);
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider.upgrade().expect("original service owner");
        assert!(matches!(
            service.request_module(&callee, &bifs, declaration(plan.limits())),
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        let waiter = pending(service.request_module(&caller, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let primary = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        // PID routes exist only when more than one scheduler shares the
        // directory, which is the default daemon shape.
        let mut schedulers = SchedulerSet::build(primary, 2).into_schedulers();
        let scheduler = &mut schedulers[0];
        for module in [callee, caller] {
            scheduler
                .activate_portable_module(module)
                .expect("module publication");
        }
        let driver = scheduler
            .activate_portable_module(driver)
            .expect("loop driver");
        let mut run = |iterations: i64| -> u64 {
            let function = scheduler.atom_table().intern("run").expect("run atom");
            let entry = scheduler
                .prepare_selected_direct_entry(
                    function,
                    &[erly_etf::Term::Integer(iterations as i32)],
                )
                .expect("original direct entry");
            let before = scheduler.test_route_resolutions();
            let pid = scheduler
                .try_spawn_activated_boot_driver(Arc::clone(&driver), entry)
                .expect("loop entry");
            for _ in 0..(100 * iterations as usize + 10_000) {
                match scheduler.run_one() {
                    RunResult::Exited(owner, _, _) if owner == pid => {
                        return scheduler.test_route_resolutions() - before;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("loop raised {error:?}")
                    }
                    _ => {}
                }
            }
            panic!("loop exceeded the original scheduler step bound");
        };
        execution_word_invocation::observation::begin(source, 256);
        let short = run(20);
        let long = run(220);
        let counts = execution_word_invocation::observation::snapshot();
        assert!(
            counts.exits[3] > 0,
            "the generated caller made external calls: {counts:?}"
        );
        // hot/1 makes four external calls per iteration.
        let per_call = (long - short) as f64 / (200.0 * 4.0);
        assert!(
            per_call <= MAX_ROUTE_RESOLUTIONS_PER_EXTERNAL_CALL,
            "{per_call} route resolutions per generated external call \
             (short run {short}, long run {long})"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_nested_external_callers_resume_once_from_deep_bank() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};

        for depth in [0, 1, 16, 64] {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let plan = production_plan(&bifs);
            let first = lowered_fixture_module("jit_nested_external_a", &bifs);
            let second = lowered_fixture_module("jit_nested_external_b", &bifs);
            let driver = lowered_fixture_module("jit_nested_external_drv", &bifs);
            let raw_source = |module: &dreamvm_ir::DreamModule| {
                let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
                    panic!("committed source-backed fixture");
                };
                source
            };
            let sources = [raw_source(&first), raw_source(&second)];
            let entry = first
                .resolve_exported_function(&erly_symbols::Atom::known("descend"), 1)
                .expect("actual exported recursive head");
            let function = first.function_at_ip(entry).expect("actual head");
            let offset = first.instructions.iter().position(|instruction| matches!(instruction,
                dreamvm_ir::Instruction::CallExt { dest, .. }
                    if first.atom_image.get(dest.module).unwrap().as_str() == "jit_nested_external_b"))
                .expect("actual non-tail external call");
            let selector = dreamvm_native_code::NativeBoundarySelector::new(
                dreamvm_native_code::SharedNativeDefinitionIdentity::new(
                    first.metadata.source_identity,
                    dreamvm_native_code::NativeFunctionIdentity::new(
                        function.entry.0,
                        dreamvm_native_code::NativeFunctionRole::Entry,
                    ),
                ),
                dreamvm_native_code::NativeSourceLocation::BeamInstruction {
                    offset: offset as u64,
                },
                "jit_nested_external_b",
                "descend",
                1,
            );
            let probe = dreamvm_native_code::NativeBoundaryProbe::install(selector)
                .expect("exact original CallExt observer");
            let (construction, provider) =
                execution_word_invocation::build_selected_integer((*plan).clone());
            let service = provider.upgrade().expect("original service owner");
            for module in [&first, &second] {
                let waiter =
                    pending(service.request_module(module, &bifs, declaration(plan.limits())));
                assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            }
            drop(service);

            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("qualified real scheduler");
            scheduler
                .activate_portable_module(first)
                .expect("first callable publication");
            scheduler
                .activate_portable_module(second)
                .expect("second callable publication");
            let activated = scheduler
                .activate_portable_module(driver)
                .expect("bytecode driver");
            let function = scheduler.atom_table().intern("entry").expect("entry atom");
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[erly_etf::Term::Integer(depth)])
                .expect("ordinary direct entry");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .expect("driver");
            execution_word_invocation::deep_external_observation::begin(sources);
            let mut finished = false;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, reason, value) if owner == pid => {
                        assert!(matches!(reason, SchedulerExitReason::Normal));
                        let expected = if depth == 0 {
                            erly_etf::Term::SmallInteger(0)
                        } else {
                            erly_etf::Term::SmallInteger(
                                u8::try_from(depth).expect("bounded depth"),
                            )
                        };
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).expect("actual return"),
                            expected
                        );
                        finished = true;
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("nested actual native caller raised: {error:?}");
                    }
                    _ => {}
                }
            }
            let counts = execution_word_invocation::deep_external_observation::finish();
            assert!(
                finished,
                "nested fixture exceeded scheduler bound: {counts:?}"
            );
            let depth = usize::try_from(depth).expect("nonnegative fixture input");
            assert_eq!(
                counts.fresh,
                depth + 1,
                "every recursive entry is actual native: {counts:?}"
            );
            assert!(
                counts.zero_parent_bank_entries > 0,
                "actual empty parent banks: {counts:?}"
            );
            assert_eq!(
                counts.maximum_parent_capacity, 0,
                "all A/B entries have no local pushes: {counts:?}"
            );
            assert_eq!(
                counts.resumed, depth,
                "one generated continuation resume per external return: {counts:?}"
            );
            assert_eq!(
                counts.duplicate_resumes, 0,
                "a continuation cannot resume twice: {counts:?}"
            );
            assert_eq!(
                counts.max_parked, depth,
                "actual live parked bank, not input depth: {counts:?}"
            );

            assert_eq!(
                counts.ready_refusals, 0,
                "ready candidate admission succeeds: {counts:?}"
            );
            assert_eq!(
                counts.integer_nominations + counts.ready_transfers,
                counts.fresh,
                "only ready transfers bypass the original nomination: {counts:?}"
            );
            if depth >= 16 {
                assert!(
                    counts.ready_transfers > 0,
                    "actual ready driver transfers: {counts:?}"
                );
                assert_eq!(
                    probe.snapshot().interpreter_callsite_hits,
                    1,
                    "only the original cold A site uses generic CallExt"
                );
            }
            drop(probe);

            let service = provider.upgrade().expect("original live service");
            let bindings: Vec<_> = lock(&service.inner.state)
                .bindings
                .iter()
                .filter_map(|slot| match slot {
                    BindingSlot::Owned(binding) => Some(Arc::downgrade(binding)),
                    _ => None,
                })
                .collect();
            assert!(!bindings.is_empty(), "actual admitted native bindings");
            service.close();
            await_closed(&service);
            assert!(
                bindings.iter().all(|binding| binding.upgrade().is_none()),
                "finished nested callers retained generated bindings"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_nonmember_tail_wrapper_keeps_useful_native_cycle() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("jit_tailchain", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let run = module
            .resolve_exported_function(&erly_symbols::Atom::known("run"), 1)
            .expect("the actual public BEAM entry");
        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider.upgrade().expect("original service owner");
        // This guard-only wrapper ends in a local tail call outside its own
        // recursion group. It has no useful native arithmetic before escaping.
        // Preserve its current typed refusal; admitting this head would change
        // the canonical prebuild choice from the useful ping/pong cycle.
        assert!(matches!(
            service.request_integer_head(&module, run, 1, &bifs, declaration(plan.limits())),
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("original selected provider");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original exact-generation activation");
        let function = scheduler.atom_table().intern("run").expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Integer(20000)])
            .expect("ordinary exported entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original runtime process");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("exact result"),
                        erly_etf::Term::Integer(20000)
                    );
                    let counts = execution_word_invocation::observation::snapshot();
                    assert!(counts.calls > 0, "actual native cycle: {counts:?}");
                    assert!(
                        counts.exits[1] > 0 && counts.resumes > 0,
                        "charged cycle yields and resumes: {counts:?}"
                    );
                    assert_eq!(counts.exits[4], 0);
                    return;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real tail cycle raised {error:?}")
                }
                _ => {}
            }
        }
        panic!("real tail cycle did not finish within its ordinary slot bound");
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_guard_free_call_matches_interpreter_debits() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;
        let run = |native: bool| {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let module = lowered_fixture_module("jit_machine_child", &bifs);
            let head = erly_symbols::Atom::known("plain_call");
            let entry_ip = module.resolve_exported_function(&head, 1).unwrap();
            let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
                panic!("committed source");
            };
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut provider = None;
            let mut scheduler = if native {
                let plan = production_plan(&bifs);
                let (construction, service) =
                    execution_word_invocation::build_selected_integer((*plan).clone());
                let owner = service.upgrade().unwrap();
                let request = owner.request_integer_head(
                    &module,
                    entry_ip,
                    1,
                    &bifs,
                    declaration(plan.limits()),
                );
                let waiter = pending(request);
                assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
                provider = Some(service);
                Scheduler::with_environment_and_native_code_service(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                    construction,
                )
                .unwrap()
            } else {
                Scheduler::with_environment(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                    environment,
                )
                .unwrap()
            };
            let activated = scheduler
                .activate_portable_module(Arc::clone(&module))
                .unwrap();
            let function = scheduler.atom_table().intern("plain_call_entry").unwrap();
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[Term::SmallInteger(7)])
                .unwrap();
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .unwrap();
            execution_word_invocation::observation::begin(source, 256);
            let before = scheduler.vm_registries().runtime_metrics.reductions_total();
            let mut result = None;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == pid =>
                    {
                        result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("guard-free Call: {error:?}")
                    }
                    _ => {}
                }
            }
            let result = result.expect("bounded actual guard-free Call run");
            let reductions = scheduler.vm_registries().runtime_metrics.reductions_total() - before;
            let counts = execution_word_invocation::observation::snapshot();
            if let Some(service) = provider.and_then(|provider| provider.upgrade()) {
                service.close();
                await_closed(&service);
            }
            (result, reductions, counts)
        };
        let called = run(true);
        let called_control = run(false);
        assert_eq!(called.0, Term::SmallInteger(0));
        assert_eq!(called.0, called_control.0);
        assert_eq!(
            called.1, called_control.1,
            "guard-free Call debit matches bytecode"
        );
        assert!(
            called.2.calls > 0,
            "actual guard-free Call body: {:?}",
            called.2
        );
        assert_eq!(called.2.exits, [1, 0, 0, 0, 0]);
        assert_eq!(called_control.2.calls, 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    fn real_scheduler_multiply(
        fixture: &str,
        head: &str,
        arguments: &[erly_etf::Term],
        native: bool,
    ) -> (
        erly_etf::Term,
        execution_word_invocation::observation::Counts,
    ) {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module = lowered_fixture_module(fixture, &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = if native {
            let plan = production_plan(&bifs);
            let (construction, provider) =
                execution_word_invocation::build_selected_integer((*plan).clone());
            let service = provider.upgrade().expect("original service owner");
            let entry = module
                .resolve_exported_function(&erly_symbols::Atom::known(head), arguments.len() as u32)
                .expect("actual exported arithmetic head");
            let waiter = pending(service.request_integer_head(
                &module,
                entry,
                arguments.len() as u32,
                &bifs,
                declaration(plan.limits()),
            ));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
            drop(service);
            Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("selected original runtime")
        } else {
            Scheduler::with_environment(dreamvm_atom_table::AtomTable::default(), bifs, environment)
                .expect("independent interpreter runtime")
        };
        let activated = scheduler
            .activate_portable_module(module)
            .expect("real exact-generation activation");
        let function = scheduler.atom_table().intern(head).expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, arguments)
            .expect("original argument cohort");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original runtime process");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    return (
                        dreamvm_etf::owned_to_etf(value).expect("exact arithmetic result"),
                        execution_word_invocation::observation::snapshot(),
                    );
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = error
                    else {
                        panic!("{fixture}:{head} {arguments:?} native={native}: {error:?}");
                    };
                    let (_, _, reason, trace) = exception.into_parts();
                    panic!(
                        "{fixture}:{head} {arguments:?} native={native}: {:?}, {:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(trace)
                    );
                }
                _ => {}
            }
        }
        panic!("real multiplication consumer exceeded its ordinary slot bound");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_small_multiply_loop_yields() {
        let args = [
            erly_etf::Term::Integer(20000),
            erly_etf::Term::SmallInteger(0),
        ];
        let (actual, counts) = real_scheduler_multiply("lattice_loop", "run", &args, true);
        assert_eq!(actual, erly_etf::Term::Integer(600090000));
        assert!(
            counts.calls > 0 && counts.exits[1] > 0 && counts.resumes > 0,
            "actual charged arithmetic loop: {counts:?}"
        );
        assert_eq!(
            counts.exits[3], 0,
            "fitting products stay native: {counts:?}"
        );
        let (interpreted, counts) = real_scheduler_multiply("lattice_loop", "run", &args, false);
        assert_eq!(actual, interpreted);
        assert_eq!(counts.calls, 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_small_multiply_factorial_and_range_deopt() {
        // Initial boot executes bytecode before its first native local call.
        // The deeper case includes actual native multiplication and deopt;
        // short calls also preserve exact results across that entry boundary.
        for n in [12, 19, 20, 21, 40] {
            let args = [erly_etf::Term::SmallInteger(n)];
            let (actual, counts) = real_scheduler_multiply("factorial", "fact", &args, true);
            let (interpreted, control) = real_scheduler_multiply("factorial", "fact", &args, false);
            assert_eq!(actual, interpreted, "factorial({n})");
            assert!(
                counts.calls > 0,
                "actual multiplication invocation: {counts:?}"
            );
            assert_eq!(control.calls, 0);
            if n == 12 {
                assert_eq!(actual, erly_etf::Term::Integer(479001600));
                assert_eq!(counts.exits[3], 0);
            } else if n == 40 {
                assert!(
                    counts.exits[3] > 0,
                    "factorial({n}) oversized product deopts: {counts:?}"
                );
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_small_multiply_signed_boundaries() {
        use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN};
        let cases = [
            ("scale", 1, 0, false),
            ("scale", 1, 1, false),
            ("scale", 1, -1, false),
            ("scale", 1, FIXNUM_MAX / 3, false),
            ("scale", 1, FIXNUM_MIN / 3, false),
            // The selected entry runs the first multiply. An out-of-range
            // Small result deoptimizes before publication; bytecode computes it.
            ("scale", 1, FIXNUM_MAX / 3 + 1, true),
            ("scale", 1, FIXNUM_MIN / 3 - 1, true),
            ("scale", 2, 1, false),
            ("scale", 2, FIXNUM_MAX / 9, false),
            ("double", 2, FIXNUM_MIN / 4, false),
            ("double", 2, FIXNUM_MIN / 4 - 1, true),
            ("double", 2, FIXNUM_MAX / 4 + 1, true),
            ("scale", 3, 1, false),
            ("scale", 3, -1, false),
            ("scale", 3, FIXNUM_MAX / 27, false),
            ("scale", 3, FIXNUM_MIN / 27, false),
            ("scale", 3, FIXNUM_MAX / 27 + 1, true),
            ("scale", 3, FIXNUM_MIN / 27 - 1, true),
            ("square", 1, 0, false),
            ("square", 1, -(1 << 29), false),
            ("square", 1, 1 << 30, true),
            ("square", 1, 1 << 32, true),
            ("square", 1, -(1 << 32), true),
            ("square", 1, FIXNUM_MAX, true),
            ("square", 1, FIXNUM_MIN, true),
        ];
        for (head, n, value, deopt) in cases {
            let args = [
                erly_etf::Term::SmallInteger(n),
                erly_etf::Term::BigInt(erly_etf::BigInt {
                    sign: if value < 0 {
                        erly_etf::Sign::Negative
                    } else {
                        erly_etf::Sign::Positive
                    },
                    digits: value.unsigned_abs().to_le_bytes().to_vec(),
                }),
            ];
            let (interpreted, control) =
                real_scheduler_multiply("jit_small_multiply", head, &args, false);
            let (actual, counts) = real_scheduler_multiply("jit_small_multiply", head, &args, true);
            assert_eq!(actual, interpreted, "{head}({n}, {value})");
            let expected = if head == "scale" {
                i128::from(value) * (-3_i128).pow(u32::from(n))
            } else if head == "double" {
                i128::from(value) * 2_i128.pow(u32::from(n))
            } else {
                i128::from(value) * i128::from(value)
            };
            let exact = if (0..=255).contains(&expected) {
                erly_etf::Term::SmallInteger(expected as u8)
            } else if let Ok(value) = i32::try_from(expected) {
                erly_etf::Term::Integer(value)
            } else {
                let mut digits = expected.unsigned_abs().to_le_bytes().to_vec();
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                erly_etf::Term::BigInt(erly_etf::BigInt {
                    sign: if expected < 0 {
                        erly_etf::Sign::Negative
                    } else {
                        erly_etf::Sign::Positive
                    },
                    digits,
                })
            };
            assert_eq!(actual, exact, "exact product of {value}");
            assert!(counts.calls > 0, "actual signed product: {counts:?}");
            assert_eq!(
                counts.exits[3] > 0,
                deopt,
                "{head}({n}, {value}): {counts:?}"
            );
            assert_eq!(
                counts.exits[4], 0,
                "no invalid generated refusal: {counts:?}"
            );
            assert_eq!(control.calls, 0);
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RetainedCallerAction {
        Return,
        QuietReturn,
        PendingEpoch,
        CandidateEpoch,
        TraceFrontier,
        SignalFrontier,
        MajorGc,
        MinorGc,
        Observe,
        Cancel,
        CodeBarrier,
        Repeat(u8),
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[derive(Debug)]
    struct RetainedCallerRun {
        outcome: Option<Result<erly_etf::Term, (erly_etf::Term, erly_etf::Term)>>,
        observation: Option<erly_etf::Term>,
        reductions: u64,
        retained_calls: usize,
        zero_parent_bank_entries: usize,
        maximum_parent_capacity: usize,
        ready_transfers: usize,
        ready_refusals: usize,
        candidate_epoch_changes: usize,
        refused_candidate_entries: usize,
        refused_candidate_retirements: usize,
        ready_boundary: Option<dreamvm_native_code::NativeBoundarySnapshot>,
        trace_publications: usize,
        signal_publications: usize,
        signal_pending_at_pause: Option<usize>,
        signal_banks_at_pause: Option<(usize, usize, usize)>,
        traced_callee_calls: u64,
        retained_parents: usize,
        published_external_parents: usize,
        recollected_parents: usize,
        parent_capacity_refusals: usize,
        epoch_changes: usize,
        epoch_banks: usize,
        epoch_parents: usize,
        max_owned_controls: usize,
        collections: u64,
        collection_ends: Vec<dreamvm_gc::GcObservationSnapshot>,
        put_boundary: Option<dreamvm_native_code::NativeBoundarySnapshot>,
        nested_execution: Option<execution_word_invocation::observation::Counts>,
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    impl RetainedCallerRun {
        fn paid_gc_reductions(&self) -> u64 {
            let mut passes = 0;
            let mut reductions = 0;
            for collection in &self.collection_ends {
                // Each observation identifies one committed ordinary invoice.
                // Physical survivor totals cannot reconstruct semantic moved
                // words, exact exclusions or the additional resize debit.
                let completed = collection.minor_passes + collection.major_full_sweep_passes;
                assert_eq!(completed, 1, "{collection:?}");
                assert_eq!(collection.hibernate_requests, 0, "{collection:?}");
                passes += completed;
                assert!(collection.ordinary_reductions > 0, "{collection:?}");
                reductions += collection.ordinary_reductions;
            }
            assert_eq!(passes, self.collections, "{self:?}");
            reductions
        }

        fn assert_same_semantic_reductions(&self, control: &Self) {
            let native_gc = self.paid_gc_reductions();
            let control_gc = control.paid_gc_reductions();
            let native_semantic = self.reductions.checked_sub(native_gc).unwrap();
            let control_semantic = control.reductions.checked_sub(control_gc).unwrap();
            assert_eq!(
                native_semantic, control_semantic,
                "exact semantic debits; native={self:?}; control={control:?}"
            );
            // Physical native storage may change collection cadence. Preserve
            // the exact total by joining the common semantic debit with each
            // product's actual independently observed collector work.
            assert_eq!(self.reductions, control_semantic + native_gc);
            assert_eq!(control.reductions, native_semantic + control_gc);
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    fn real_scheduler_retained_external(
        native: bool,
        head: &str,
        action: RetainedCallerAction,
    ) -> RetainedCallerRun {
        real_scheduler_retained_external_from(native, "jit_retained_external", head, action)
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    fn real_scheduler_retained_external_from(
        native: bool,
        caller_name: &str,
        head: &str,
        action: RetainedCallerAction,
    ) -> RetainedCallerRun {
        real_scheduler_retained_external_with_capacity(native, caller_name, head, action, 256)
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    fn real_scheduler_retained_external_with_capacity(
        native: bool,
        caller_name: &str,
        head: &str,
        action: RetainedCallerAction,
        parent_capacity: usize,
    ) -> RetainedCallerRun {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let recursive = caller_name == "jit_retained_recursive";
        let machine_child = caller_name == "jit_machine_child";
        let caller = lowered_fixture_module(caller_name, &bifs);
        if machine_child {
            // The prefix consumes actual interpreted debits. Only hold/2 is
            // the prepared native caller, with its single external call.
            for head in ["run", "burn"] {
                let arity = if head == "run" { 2 } else { 1 };
                let entry = caller
                    .resolve_exported_function(&erly_symbols::Atom::known(head), arity)
                    .or_else(|| {
                        caller
                            .functions
                            .iter()
                            .find(|function| {
                                function.arity == arity
                                    && caller
                                        .atom_image
                                        .get(function.name)
                                        .is_some_and(|name| name.as_str() == head)
                            })
                            .and_then(|function| caller.label_offsets.get(&function.entry).copied())
                    })
                    .expect("real interpreted prefix head");
                caller.jit_skip_mark(entry);
            }
        }
        let target = lowered_fixture_module("jit_retained_external_target", &bifs);
        let observer = lowered_fixture_module("jit_retained_external_observer", &bifs);
        let nested = lowered_fixture_module("rec_hold", &bifs);
        let chained = (head == "hold_chain")
            .then(|| lowered_fixture_module("jit_retained_recursive_callee", &bifs));
        let chained_entry = chained.as_ref().map(|module| {
            module
                .resolve_exported_function(&erly_symbols::Atom::known("hold"), 2)
                .unwrap()
        });
        let source = |module: &dreamvm_ir::DreamModule| match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("committed source-backed fixture"),
        };
        let sources = [source(&caller), source(chained.as_ref().unwrap_or(&nested))];
        let ready_selector = (head == "hold_chain").then(|| {
            let entry = caller.resolve_exported_function(&erly_symbols::Atom::known(head), 2).unwrap();
            let function = caller.function_at_ip(entry).unwrap();
            let offset = caller.instructions.iter().position(|instruction| matches!(instruction,
                dreamvm_ir::Instruction::CallExt { dest, .. }
                    if caller.atom_image.get(dest.module).unwrap().as_str() == "jit_retained_recursive_callee"))
                .expect("actual A to B non-tail call");
            dreamvm_native_code::NativeBoundarySelector::new(
                dreamvm_native_code::SharedNativeDefinitionIdentity::new(caller.metadata.source_identity,
                    dreamvm_native_code::NativeFunctionIdentity::new(function.entry.0, dreamvm_native_code::NativeFunctionRole::Entry)),
                dreamvm_native_code::NativeSourceLocation::BeamInstruction { offset: offset as u64 },
                "jit_retained_recursive_callee", "hold", 2)
        });
        let candidate_caller_entry = caller
            .resolve_exported_function(&erly_symbols::Atom::known(head), 2)
            .unwrap();
        let trace_frontier = ready_selector.as_ref().map(|selector| {
            let dreamvm_native_code::NativeSourceLocation::BeamInstruction { offset } =
                selector.callsite()
            else {
                unreachable!("real BEAM source selector");
            };
            dreamvm_ir::InstructionSource {
                function: dreamvm_ir::FunctionSourceIdentity {
                    module: caller.semantic_identity(),
                    entry: caller.function_at_ip(candidate_caller_entry).unwrap().entry,
                },
                offset: dreamvm_ir::InstructionOffset::new(offset as usize),
            }
        });
        let put_selector = (head == "hold_retire").then(|| {
            let entry = target
                .resolve_exported_function(&erly_symbols::Atom::known("retire_nested"), 1)
                .unwrap();
            let function = target.function_at_ip(entry).unwrap();
            let offset = target
                .instructions
                .iter()
                .position(|instruction| {
                    matches!(instruction, dreamvm_ir::Instruction::CallExt { dest, .. }
                    if target.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                        && target.atom_image.get(dest.function).unwrap().as_str() == "put")
                })
                .expect("actual put source before nested native work");
            dreamvm_native_code::NativeBoundarySelector::new(
                dreamvm_native_code::SharedNativeDefinitionIdentity::new(
                    target.metadata.source_identity,
                    dreamvm_native_code::NativeFunctionIdentity::new(
                        function.entry.0,
                        dreamvm_native_code::NativeFunctionRole::Entry,
                    ),
                ),
                dreamvm_native_code::NativeSourceLocation::BeamInstruction {
                    offset: offset as u64,
                },
                "erlang",
                "put",
                2,
            )
        });
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut provider = None;
        let mut scheduler = if native {
            let plan = production_plan(&bifs);
            let (construction, service) =
                execution_word_invocation::build_selected_integer((*plan).clone());
            let owner = service.upgrade().expect("original native service");
            let entry = caller
                .resolve_exported_function(&erly_symbols::Atom::known(head), 2)
                .unwrap();
            let waiter = pending(owner.request_integer_head(
                &caller,
                entry,
                2,
                &bifs,
                declaration(plan.limits()),
            ));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            if matches!(head, "hold_native" | "hold_retire") || machine_child {
                let entry = nested
                    .resolve_exported_function(
                        &erly_symbols::Atom::known(if machine_child {
                            "hold"
                        } else {
                            "hold_unwind"
                        }),
                        2,
                    )
                    .unwrap();
                let waiter = pending(owner.request_integer_head(
                    &nested,
                    entry,
                    2,
                    &bifs,
                    declaration(plan.limits()),
                ));
                assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            }
            if let Some(chained) = &chained {
                let waiter = pending(owner.request_integer_head(
                    chained,
                    chained_entry.unwrap(),
                    2,
                    &bifs,
                    declaration(plan.limits()),
                ));
                assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            }
            drop(owner);
            provider = Some(service);
            Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .unwrap()
        } else {
            Scheduler::with_environment(dreamvm_atom_table::AtomTable::default(), bifs, environment)
                .unwrap()
        };
        let caller_driver = scheduler.activate_portable_module(caller).unwrap();
        scheduler.activate_portable_module(target).unwrap();
        scheduler.activate_portable_module(nested).unwrap();
        if let Some(chained) = chained {
            scheduler.activate_portable_module(chained).unwrap();
        }
        let observer = scheduler.activate_portable_module(observer).unwrap();
        if let Some(service) = provider.as_ref().and_then(|provider| provider.upgrade()) {
            let callable = scheduler
                .code_server()
                .admit_current_module(&erly_symbols::Atom::known(caller_name))
                .expect("actual published callable generation");
            let module = callable.module().module();
            let entry = module
                .resolve_exported_function(&erly_symbols::Atom::known(head), 2)
                .expect("the exact tested export");
            assert!(
                service.integer_entry_ready(&callable, entry, 2),
                "published native entry {head}/2 at {entry}"
            );
            let range = module
                .function_instruction_range(module.function_at_ip(entry).unwrap())
                .unwrap();
            assert!(
                !integer_entry_is_declined_before_nomination(
                    &module.instructions[range.clone()],
                    scheduler.arc_environment().bifs.bif_table.as_ref()
                ),
                "opaque transport remains nominated for {head}/2: {:?}",
                &module.instructions[range]
            );
        }
        let expected = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("kept")),
            erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(73)]),
            erly_etf::Term::Binary(vec![0x5a; 64]),
        ]);
        let put_probe = put_selector.map(|selector| {
            dreamvm_native_code::NativeBoundaryProbe::install(selector)
                .expect("exact original put boundary")
        });
        let ready_probe = ready_selector.map(|selector| {
            dreamvm_native_code::NativeBoundaryProbe::install(selector)
                .expect("exact original ready source")
        });
        let mut result = RetainedCallerRun {
            outcome: None,
            observation: None,
            reductions: 0,
            retained_calls: 0,
            zero_parent_bank_entries: 0,
            maximum_parent_capacity: 0,
            ready_transfers: 0,
            ready_refusals: 0,
            candidate_epoch_changes: 0,
            refused_candidate_entries: 0,
            refused_candidate_retirements: 0,
            ready_boundary: None,
            trace_publications: 0,
            signal_publications: 0,
            signal_pending_at_pause: None,
            signal_banks_at_pause: None,
            traced_callee_calls: 0,
            retained_parents: 0,
            published_external_parents: 0,
            recollected_parents: 0,
            parent_capacity_refusals: 0,
            epoch_changes: 0,
            epoch_banks: 0,
            epoch_parents: 0,
            max_owned_controls: 0,
            collections: 0,
            collection_ends: Vec::new(),
            put_boundary: None,
            nested_execution: None,
        };
        // Warm the actual external source and positive target under this same
        // activated owner. The second invocation is the retained consumer.
        let measured = match action {
            RetainedCallerAction::Repeat(count) => i32::from(count),
            _ if recursive => 16,
            _ if machine_child => 224,
            _ => 64,
        };
        for (measured_run, depth) in [(false, if recursive { 1 } else { 0 }), (true, measured)] {
            let repeated = measured_run && matches!(action, RetainedCallerAction::Repeat(_));
            let function = scheduler
                .atom_table()
                .intern(if machine_child {
                    "run"
                } else if repeated {
                    if head == "hold_retire" {
                        "repeat_retire"
                    } else {
                        "repeat"
                    }
                } else {
                    head
                })
                .unwrap();
            let function = if recursive {
                scheduler
                    .atom_table()
                    .intern(&format!("recursive_{head}"))
                    .unwrap()
            } else {
                function
            };
            let entry = scheduler
                .prepare_selected_direct_entry(
                    function,
                    &[erly_etf::Term::Integer(depth), expected.clone()],
                )
                .unwrap();
            let pid = scheduler
                .try_spawn_activated_boot_driver(
                    Arc::clone(if machine_child {
                        &caller_driver
                    } else {
                        &observer
                    }),
                    entry,
                )
                .unwrap();
            let signal_from = (measured_run && action == RetainedCallerAction::SignalFrontier)
                .then(|| scheduler.test_admit_resident(Default::default()));
            if !matches!(
                action,
                RetainedCallerAction::Repeat(_) | RetainedCallerAction::QuietReturn
            ) {
                scheduler
                    .test_with_resident_mut_preserving_membership(&pid, |process| {
                        process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
                    })
                    .unwrap();
            }
            let before = scheduler.vm_registries().runtime_metrics.reductions_total();
            let gc_before = scheduler.vm_registries().gc_accounting.totals().0;
            if let Some(probe) = &put_probe {
                probe.reset();
            }
            if let Some(probe) = &ready_probe {
                probe.reset();
            }
            if head == "hold_retire" || action == RetainedCallerAction::QuietReturn || machine_child
            {
                execution_word_invocation::observation::begin(sources[1], 256);
            } else if recursive {
                execution_word_invocation::observation::begin(sources[0], parent_capacity);
            }
            let mut inspected = None;
            let mut inspection_finished = false;
            let mut acted = !measured_run;
            let mut finished = false;
            let mut outcome = None;
            if measured_run {
                execution_word_invocation::deep_external_observation::begin(sources);
                if native && action == RetainedCallerAction::CandidateEpoch {
                    execution_word_invocation::deep_external_observation::arm_epoch_after_candidate(
                        sources[0],
                        candidate_caller_entry,
                    );
                }
                if native && action == RetainedCallerAction::PendingEpoch {
                    execution_word_invocation::deep_external_observation::arm_epoch_after_retention(
                        sources[1],
                        chained_entry.unwrap(),
                    );
                }
            }
            dreamvm_gc::reset_gc_observation();
            for _ in 0..20000 {
                let step = if measured_run
                    && matches!(
                        action,
                        RetainedCallerAction::TraceFrontier | RetainedCallerAction::SignalFrontier
                    )
                    && result.trace_publications + result.signal_publications == 0
                {
                    let environment = scheduler.arc_environment();
                    let vm = Arc::clone(&environment.vm_registries);
                    let trace_barrier = environment
                        .code_server
                        .lock()
                        .unwrap()
                        .trace_code_barrier_handle();
                    let tracer = pid.clone();
                    let signal_from = signal_from.clone();
                    let (step, published) = dreamvm_interp::with_native_call_trace_frontier(
                        trace_frontier.unwrap(),
                        move |resident_ops| {
                            if let Some(from) = signal_from {
                                assert_ne!(from, tracer, "a distinct actual signal sender");
                                assert!(resident_ops.enqueue_exit_signal(
                                    &tracer,
                                    from,
                                    dreamvm_process::ExitReason::Normal,
                                    false,
                                    false,
                                ));
                                assert!(resident_ops.exact_current_has_pending_signal());
                                return;
                            }
                            use dreamvm_bif_erlang::trace::*;
                            let module = erly_symbols::Atom::known("jit_retained_recursive_callee");
                            let function = erly_symbols::Atom::known("hold");
                            let mut preparation = SelectedTraceCallPatternPreparation::default();
                            assert!(
                                preparation
                                    .resume(&[(module, function, 2)], usize::MAX, |_| {})
                                    .unwrap()
                            );
                            let key = dreamvm_trace::registry::MfaKey {
                                module: "jit_retained_recursive_callee".into(),
                                function: "hold".into(),
                                arity: 2,
                            };
                            let tracer = dreamvm_trace::registry::MetaTracer::Process(tracer);
                            assert!(
                                publish_selected_call_pattern_options_if_generation(
                                    &vm,
                                    selected_trace_pattern_generation(&vm),
                                    dreamvm_trace::registry::SESSION_DEFAULT,
                                    (
                                        key,
                                        SelectedTraceCallPatternOptions {
                                            meta: true,
                                            call_count: Some(SelectedCallCountOperation::Enable),
                                            ..Default::default()
                                        },
                                        Some(&tracer)
                                    ),
                                    &mut preparation,
                                    SelectedTracePatternPublication::Enable,
                                    |_| {},
                                )
                                .is_ok()
                            );
                            // Use the original post-publication trace code barrier so both VM and module epochs advance.
                            trace_barrier.bump();
                        },
                        || scheduler.run_one(),
                    );
                    if action == RetainedCallerAction::SignalFrontier {
                        result.signal_publications += usize::from(published);
                    } else {
                        result.trace_publications += usize::from(published);
                    }
                    step
                } else {
                    scheduler.run_one()
                };
                let collections = dreamvm_gc::take_gc_observation();
                if measured_run
                    && collections.minor_passes + collections.major_full_sweep_passes != 0
                {
                    // The collector records actual committed stats. These
                    // scalar counters neither publish nor inspect native banks.
                    result.collection_ends.push(collections);
                }
                if matches!(head, "hold_pause" | "hold_zero_pause" | "hold_chain")
                    && inspected.is_none()
                    && scheduler.test_at_receive_boundary(
                        &pid,
                        "jit_retained_external_target",
                        if head != "hold_pause" {
                            "paused_zero"
                        } else {
                            "grow_pause"
                        },
                        if head != "hold_pause" { 0 } else { 2 },
                    )
                {
                    if measured_run && action == RetainedCallerAction::SignalFrontier {
                        result.signal_pending_at_pause = scheduler
                            .test_with_resident_mut_preserving_membership(&pid, |process| {
                                process.pending_signal_len()
                            });
                    }
                    if native && measured_run {
                        let (banks, parents, reserved, _) =
                            scheduler.test_retained_native_integer_banks(&pid).unwrap();
                        if matches!(
                            action,
                            RetainedCallerAction::PendingEpoch
                                | RetainedCallerAction::CandidateEpoch
                                | RetainedCallerAction::TraceFrontier
                                | RetainedCallerAction::SignalFrontier
                        ) {
                            if action == RetainedCallerAction::SignalFrontier {
                                result.signal_banks_at_pause = Some((banks, parents, reserved));
                            } else if action == RetainedCallerAction::CandidateEpoch {
                                assert_eq!(
                                    (banks, parents, reserved),
                                    (1, 8, 9),
                                    "candidate invalidation at A->B retires A and lets re-entered B retain its own bank before uninvalidated C"
                                );
                            } else {
                                assert_eq!(
                                    (banks, parents, reserved),
                                    (0, 0, 0),
                                    "epoch materialization and cold B-to-C fallback leave canonical frames"
                                );
                            }
                        } else {
                            if head == "hold_chain"
                                && action != RetainedCallerAction::CandidateEpoch
                            {
                                assert_eq!(
                                    (banks, parents),
                                    (2, 24),
                                    "ready A16 and native B8 retain their actual banks"
                                );
                            }
                            assert!(
                                banks > 0
                                    && (if recursive { parents > 0 } else { parents == 0 })
                                    && reserved > 0,
                                "actual opaque current Y remains attached below interpreted pressure"
                            );
                        }
                    }
                    if measured_run && action == RetainedCallerAction::Cancel {
                        scheduler.terminate_process(&pid, dreamvm_process::ExitReason::Kill);
                        acted = true;
                    } else {
                        if measured_run
                            && matches!(
                                action,
                                RetainedCallerAction::MajorGc | RetainedCallerAction::MinorGc
                            )
                        {
                            let collections = scheduler.vm_registries().gc_accounting.totals().0;
                            let caller_root_generation = if native {
                                let heap = scheduler
                                    .test_selected_process_heap_observation(&pid)
                                    .expect(
                                        "the retained caller root belongs to the selected heap",
                                    );
                                Some(fixture_root_generation(&heap))
                            } else {
                                None
                            };
                            if native
                                && action == RetainedCallerAction::MinorGc
                                && head == "hold_pause"
                                && !recursive
                            {
                                assert_eq!(
                                    caller_root_generation,
                                    Some(FixtureRootGeneration::Old),
                                    "the controlled grow_pause fixture reaches an Old caller root before Minor GC"
                                );
                            }
                            let old = scheduler
                                .test_retained_native_integer_banks(&pid)
                                .and_then(|(_, _, _, word)| word);
                            if action == RetainedCallerAction::MajorGc {
                                assert!(scheduler.test_request_major_gc(&pid, &pid, 97101));
                            } else {
                                assert!(scheduler.test_request_minor_gc(&pid, &pid, 97102));
                            }
                            for _ in 0..1000 {
                                scheduler.run_one();
                                let committed = dreamvm_gc::take_gc_observation();
                                if measured_run
                                    && committed.minor_passes + committed.major_full_sweep_passes
                                        != 0
                                {
                                    result.collection_ends.push(committed);
                                }
                                if scheduler.vm_registries().gc_accounting.totals().0 > collections
                                {
                                    break;
                                }
                            }
                            assert!(
                                scheduler.vm_registries().gc_accounting.totals().0 > collections
                            );
                            if native {
                                let rewritten = scheduler
                                    .test_retained_native_integer_banks(&pid)
                                    .unwrap()
                                    .3;
                                let old = old.expect("the retained caller bank has its root");
                                let rewritten = rewritten
                                    .expect("collection preserves the retained caller bank root");
                                match (action, caller_root_generation) {
                                    (RetainedCallerAction::MajorGc, _) => assert_ne!(
                                        old, rewritten,
                                        "Major GC rewrites the attached caller bank root"
                                    ),
                                    (
                                        RetainedCallerAction::MinorGc,
                                        Some(FixtureRootGeneration::Old),
                                    ) => assert_eq!(
                                        old, rewritten,
                                        "Minor GC preserves the attached Old caller bank root"
                                    ),
                                    (
                                        RetainedCallerAction::MinorGc,
                                        Some(FixtureRootGeneration::Young),
                                    ) => assert_ne!(
                                        old, rewritten,
                                        "Minor GC rewrites the attached Young caller bank root"
                                    ),
                                    _ => unreachable!("only explicit GC actions reach this branch"),
                                }
                            }
                        }
                        let function = scheduler
                            .atom_table()
                            .intern(if head == "hold_chain" {
                                "inspect_deep"
                            } else {
                                "inspect"
                            })
                            .unwrap();
                        let entry = scheduler
                            .prepare_selected_direct_entry(
                                function,
                                &[erly_etf::Term::Pid(pid.to_erly())],
                            )
                            .unwrap();
                        inspected = Some(
                            scheduler
                                .try_spawn_activated_boot_driver(Arc::clone(&observer), entry)
                                .unwrap(),
                        );
                        acted = true;
                    }
                }
                if measured_run
                    && action == RetainedCallerAction::CodeBarrier
                    && !acted
                    && (!native
                        || scheduler
                            .test_retained_native_integer_banks(&pid)
                            .is_some_and(|value| value.0 > 0))
                {
                    scheduler.test_trace_code_barrier();
                    acted = true;
                }
                if measured_run
                    && (action == RetainedCallerAction::MajorGc
                        || (machine_child && action == RetainedCallerAction::MinorGc))
                    && (head == "hold_native" || machine_child)
                    && !acted
                    && (!native
                        || scheduler
                            .test_retained_native_integer_banks(&pid)
                            .is_some_and(|value| value.0 > 0))
                {
                    if native && machine_child {
                        let (banks, parents, _, actual_root) =
                            scheduler.test_retained_native_integer_banks(&pid).unwrap();
                        assert_eq!((banks, parents), (1, 0), "actual acyclic caller attachment");
                        assert!(
                            actual_root.is_some(),
                            "opaque root in the actual caller bank"
                        );
                    }
                    if action == RetainedCallerAction::MinorGc {
                        // This allocation-free prefix has no mature objects
                        // yet. Establish the original argument's mature prefix
                        // through a real Full before requesting actual Minor.
                        // Both passes keep the same opaque native bank frozen.
                        let resumes = execution_word_invocation::observation::snapshot().resumes;
                        for major in [true, false] {
                            let original = native.then(|| {
                                scheduler
                                    .test_retained_native_integer_banks(&pid)
                                    .unwrap()
                                    .3
                                    .expect("the frozen caller retains its original root")
                            });
                            if major {
                                assert!(scheduler.test_request_major_gc(&pid, &pid, 97105));
                            } else {
                                assert!(scheduler.test_request_minor_gc(&pid, &pid, 97104));
                            }
                            let mut completed = false;
                            for _ in 0..1000 {
                                scheduler.run_one();
                                if native {
                                    assert_eq!(
                                        execution_word_invocation::observation::snapshot().resumes,
                                        resumes,
                                        "collection precedes native bank reentry"
                                    );
                                }
                                let committed = dreamvm_gc::take_gc_observation();
                                if committed.minor_passes + committed.major_full_sweep_passes == 0 {
                                    continue;
                                }
                                assert_eq!(
                                    (committed.minor_passes, committed.major_full_sweep_passes),
                                    if major { (0, 1) } else { (1, 0) },
                                    "the original argument matures before its actual Minor: {committed:?}"
                                );
                                result.collection_ends.push(committed);
                                completed = true;
                                break;
                            }
                            assert!(completed, "frozen caller collection completes");
                            if let Some(original) = original {
                                let (banks, parents, _, rewritten) =
                                    scheduler.test_retained_native_integer_banks(&pid).unwrap();
                                assert_eq!((banks, parents), (1, 0));
                                assert_ne!(
                                    Some(original),
                                    rewritten,
                                    "both Full and promoting Minor rewrite the original bank root"
                                );
                            }
                        }
                    } else {
                        assert!(scheduler.test_request_major_gc(&pid, &pid, 97103));
                    }
                    acted = true;
                }
                match step {
                    RunResult::Exited(owner, reason, value) if owner == pid => {
                        assert!(matches!(reason, SchedulerExitReason::Normal));
                        outcome = Some(Ok(dreamvm_etf::owned_to_etf(value).unwrap()));
                    }
                    RunResult::Exception(
                        owner,
                        dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
                    ) if owner == pid => {
                        let (_, _, reason, trace) = exception.into_parts();
                        outcome = Some(Err((
                            dreamvm_etf::owned_to_etf(reason).unwrap(),
                            dreamvm_etf::owned_to_etf(trace).unwrap(),
                        )));
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("retained caller: {error:?}")
                    }
                    RunResult::Exited(owner, reason, value)
                        if inspected.as_ref() == Some(&owner) =>
                    {
                        assert!(matches!(reason, SchedulerExitReason::Normal));
                        inspection_finished = true;
                        if measured_run {
                            result.observation = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                            if native {
                                if let Some(banks) =
                                    scheduler.test_retained_native_integer_banks(&pid)
                                {
                                    assert_eq!(
                                        banks.0, 0,
                                        "the real frame observer consumes the attached authority once"
                                    );
                                } else {
                                    assert!(
                                        outcome.is_some(),
                                        "only an exited caller can retire its frame authority"
                                    );
                                }
                            }
                        }
                    }
                    RunResult::Exception(owner, error) if inspected.as_ref() == Some(&owner) => {
                        panic!("frame observer: {error:?}")
                    }
                    _ => {}
                }
                // The observer releases the caller before returning its own
                // result. Either process may therefore exit first.
                if outcome.is_some() && (inspected.is_none() || inspection_finished) {
                    finished = true;
                    break;
                }
                if action == RetainedCallerAction::Cancel
                    && measured_run
                    && acted
                    && scheduler.process_count() == 0
                {
                    finished = true;
                    break;
                }
            }
            assert!(
                finished,
                "retained caller exceeded its scheduler turn bound"
            );
            if measured_run {
                let counts = execution_word_invocation::deep_external_observation::finish();
                if native && parent_capacity == 256 && !machine_child {
                    assert!(counts.fresh > 0, "actual native entry: {counts:?}");
                    assert!(
                        counts.retained_calls > 0
                            && (if recursive {
                                counts.retained_parents > 0
                            } else {
                                counts.retained_parents == 0
                            }),
                        "{head}/2 depth={depth}: {counts:?}"
                    );
                }
                result.outcome = outcome;
                result.reductions =
                    scheduler.vm_registries().runtime_metrics.reductions_total() - before;
                result.retained_calls = counts.retained_calls;
                result.zero_parent_bank_entries = counts.zero_parent_bank_entries;
                result.maximum_parent_capacity = counts.maximum_parent_capacity;
                result.ready_transfers = counts.ready_transfers;
                result.ready_refusals = counts.ready_refusals;
                result.candidate_epoch_changes = counts.candidate_epoch_changes;
                result.refused_candidate_entries = counts.refused_candidate_entries;
                result.refused_candidate_retirements = counts.refused_candidate_retirements;
                result.ready_boundary = ready_probe.as_ref().map(|probe| probe.snapshot());
                if action == RetainedCallerAction::TraceFrontier {
                    let vm = scheduler.vm_registries();
                    let sessions = vm.trace.read().unwrap();
                    result.traced_callee_calls = sessions
                        .get(dreamvm_trace::registry::SESSION_DEFAULT)
                        .and_then(|registry| {
                            registry.call_counts.get(&dreamvm_trace::registry::MfaKey {
                                module: "jit_retained_recursive_callee".into(),
                                function: "hold".into(),
                                arity: 2,
                            })
                        })
                        .copied()
                        .unwrap_or(0);
                }
                result.retained_parents = counts.retained_parents;
                result.published_external_parents = counts.published_external_parents;
                result.recollected_parents = counts.recollected_parents;
                result.parent_capacity_refusals = counts.parent_capacity_refusals;
                result.epoch_changes = counts.epoch_changes;
                result.epoch_banks = counts.epoch_banks;
                result.epoch_parents = counts.epoch_parents;
                result.max_owned_controls = counts.max_owned_controls;
                result.collections = scheduler.vm_registries().gc_accounting.totals().0 - gc_before;
                result.put_boundary = put_probe.as_ref().map(|probe| probe.snapshot());
                if head == "hold_retire"
                    || action == RetainedCallerAction::QuietReturn
                    || machine_child
                {
                    result.nested_execution =
                        Some(execution_word_invocation::observation::snapshot());
                }
            }
        }
        if let Some(service) = provider.and_then(|provider| provider.upgrade()) {
            service.close();
            await_closed(&service);
        }
        result
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_machine_child_yield_preserves_opaque_banks() {
        for action in [RetainedCallerAction::MinorGc, RetainedCallerAction::MajorGc] {
            let native =
                real_scheduler_retained_external_from(true, "jit_machine_child", "hold", action);
            let control =
                real_scheduler_retained_external_from(false, "jit_machine_child", "hold", action);
            assert_eq!(native.outcome, control.outcome);
            native.assert_same_semantic_reductions(&control);
            assert_eq!(native.retained_calls, 0, "no host CallOut retention");
            assert_eq!(native.ready_transfers, 0, "no host ready transfer");
            let execution = native
                .nested_execution
                .expect("actual closed child observations");
            assert!(
                execution.resumes > 0,
                "fresh child entry after the real slot end: {execution:?}"
            );
            assert_eq!(
                execution.exits[0], 1,
                "one actual child Return: {execution:?}"
            );
            assert!(
                execution.opaque_alias_observations >= 2,
                "actual caller and child bank reads: {execution:?}"
            );
            assert!(
                execution.opaque_aliases_valid && execution.opaque_root_relocated,
                "same original object in caller and child roles before and after moving GC: {execution:?}"
            );
            assert_eq!(
                execution.opaque_return_alias,
                Some(true),
                "actual returned caller X0 aliases its held T: {execution:?}"
            );
            assert!(native.collections > 0 && control.collections > 0);
            if action == RetainedCallerAction::MinorGc {
                assert!(
                    native
                        .collection_ends
                        .iter()
                        .any(|collection| collection.minor_passes > 0)
                );
            } else {
                assert!(
                    native
                        .collection_ends
                        .iter()
                        .any(|collection| collection.major_full_sweep_passes > 0)
                );
            }
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_external_matches_interpreter() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        otp.require_canonical_beam().expect("canonical OTP runtime");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dreamvm-test-fixtures/fixtures");
        let eval = format!(
            r#"code:add_patha("{}"),
            T={{kept,{{73}},binary:copy(<<90>>,64)}},
            T=jit_retained_external:hold(64,T),
            T=jit_retained_external:hold_native(64,T),
            {{'EXIT',_}}=catch jit_retained_external:hold_raise(64,T),
            {{'EXIT',{{{{badmatch,T}},_}}}}=catch jit_retained_external:hold_badmatch(64,T),
            P=spawn(jit_retained_external,hold_pause,[64,T]),
            Wait=fun W(0)->erlang:error(wait_timeout); W(N)->
                case process_info(P,status) of {{status,waiting}}->ok;
                    _->receive after 1->W(N-1) end end end,
            ok=Wait(1000), {{stack_size,4100}}=process_info(P,stack_size),
            P!continue, io:format("retained_call_oracle_ok~n"), halt()."#,
            fixtures.display(),
        );
        let output = std::process::Command::new(otp.executable("erl").unwrap())
            .args(["+S", "1:1", "+A", "0", "-noshell", "-eval", &eval])
            .output()
            .expect("run pinned native-call oracle");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "retained_call_oracle_ok"
        );
        for (head, action) in [
            ("hold", RetainedCallerAction::Return),
            ("hold_native", RetainedCallerAction::Return),
            ("hold_raise", RetainedCallerAction::Return),
            ("hold_badmatch", RetainedCallerAction::Return),
            ("hold_retire", RetainedCallerAction::Return),
            ("hold_pause", RetainedCallerAction::Observe),
            ("hold_pause", RetainedCallerAction::Cancel),
            ("hold_native", RetainedCallerAction::CodeBarrier),
        ] {
            let native = real_scheduler_retained_external(true, head, action);
            let control = real_scheduler_retained_external(false, head, action);
            assert_eq!(native.outcome, control.outcome, "{head}");
            assert_eq!(native.observation, control.observation, "{head}");
            assert!(
                native.zero_parent_bank_entries > 0,
                "actual acyclic bank: {native:?}"
            );
            if head == "hold_native" && action == RetainedCallerAction::Return {
                assert_eq!(
                    native.maximum_parent_capacity, 256,
                    "mixed empty caller and recursive callee banks: {native:?}"
                );
            }
            if action != RetainedCallerAction::Cancel {
                native.assert_same_semantic_reductions(&control);
            }
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_external_banks_survive_moving_gc() {
        for (head, action) in [
            ("hold_pause", RetainedCallerAction::MajorGc),
            ("hold_pause", RetainedCallerAction::MinorGc),
            ("hold_native", RetainedCallerAction::MajorGc),
        ] {
            let native = real_scheduler_retained_external(true, head, action);
            let control = real_scheduler_retained_external(false, head, action);
            assert_eq!(native.outcome, control.outcome, "{head}");
            assert_eq!(native.observation, control.observation, "{head}");
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_external_repeated_calls_bound_controls() {
        let native =
            real_scheduler_retained_external(true, "hold", RetainedCallerAction::Repeat(64));
        let control =
            real_scheduler_retained_external(false, "hold", RetainedCallerAction::Repeat(64));
        assert_eq!(native.outcome, control.outcome);
        native.assert_same_semantic_reductions(&control);
        assert!(
            native.retained_calls >= 32 && native.retained_parents == 0,
            "{native:?}"
        );
        assert!(native.max_owned_controls <= 4, "{native:?}");
        let retired =
            real_scheduler_retained_external(true, "hold_retire", RetainedCallerAction::Repeat(64));
        let control = real_scheduler_retained_external(
            false,
            "hold_retire",
            RetainedCallerAction::Repeat(64),
        );
        assert_eq!(retired.outcome, control.outcome);
        retired.assert_same_semantic_reductions(&control);
        assert!(retired.retained_calls >= 32, "{retired:?}");
        assert!(
            retired.max_owned_controls > 0 && retired.max_owned_controls <= 4,
            "actual retired owners stay bounded through untraced native work: {retired:?}"
        );
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_external_retirement_reduction_prefixes() {
        for count in [1, 2, 4, 8] {
            let native = real_scheduler_retained_external(
                true,
                "hold_retire",
                RetainedCallerAction::Repeat(count),
            );
            let control = real_scheduler_retained_external(
                false,
                "hold_retire",
                RetainedCallerAction::Repeat(count),
            );
            assert_eq!(native.outcome, control.outcome, "prefix={count}");
            native.assert_same_semantic_reductions(&control);
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_recursive_external_matches_interpreter() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        otp.require_canonical_beam().expect("canonical OTP runtime");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dreamvm-test-fixtures/fixtures");
        let eval = r#"code:add_patha("$FIXTURES"),
            {module,jit_retained_recursive}=code:ensure_loaded(jit_retained_recursive),
            {module,jit_retained_recursive_callee}=code:ensure_loaded(jit_retained_recursive_callee),
            {module,jit_retained_external_target}=code:ensure_loaded(jit_retained_external_target),
            T={kept,{73},binary:copy(<<90>>,64)},
            T=jit_retained_recursive:hold(16,T),
            T=jit_retained_recursive:hold_native(16,T),
            T=jit_retained_recursive:hold_zero(16,T),
            {'EXIT',{T,_}}=catch jit_retained_recursive:hold_raise(16,T),
            {'EXIT',{{badmatch,T},_}}=catch jit_retained_recursive:hold_badmatch(16,T),
            Wait=fun W(_,0)->erlang:error(wait_timeout); W(P,N)->
                case process_info(P,status) of {status,waiting}->ok;
                    _->receive after 1->W(P,N-1) end end end,
            lists:foreach(fun({H,Size})->
                P=spawn(jit_retained_recursive,H,[16,T]),R=monitor(process,P),
                ok=Wait(P,1000),{stack_size,Size}=process_info(P,stack_size),
                P!continue,
                receive {'DOWN',R,process,P,normal}->ok
                    after 1000->erlang:error(exit_timeout) end
                end,[{hold_pause,4132},{hold_zero_pause,35},{hold_chain,53}]),
            io:format("recursive_retained_oracle_ok~n"),halt()."#
            .replace("$FIXTURES", &fixtures.display().to_string());
        let output = std::process::Command::new(otp.executable("erl").unwrap())
            .args(["+S", "1:1", "+A", "0", "-noshell", "-eval", &eval])
            .output()
            .expect("run pinned recursive external-call oracle");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "recursive_retained_oracle_ok"
        );
        for (head, action) in [
            ("hold", RetainedCallerAction::Return),
            ("hold_native", RetainedCallerAction::Return),
            ("hold_raise", RetainedCallerAction::Return),
            ("hold_badmatch", RetainedCallerAction::Return),
            ("hold_zero", RetainedCallerAction::Return),
            ("hold_pause", RetainedCallerAction::Observe),
            ("hold_zero_pause", RetainedCallerAction::Observe),
            ("hold_chain", RetainedCallerAction::Observe),
            ("hold_chain", RetainedCallerAction::Cancel),
            ("hold_pause", RetainedCallerAction::Cancel),
            ("hold_native", RetainedCallerAction::CodeBarrier),
        ] {
            let native =
                real_scheduler_retained_external_from(true, "jit_retained_recursive", head, action);
            let control = real_scheduler_retained_external_from(
                false,
                "jit_retained_recursive",
                head,
                action,
            );
            assert_eq!(native.outcome, control.outcome, "{head}");
            assert_eq!(native.observation, control.observation, "{head}");
            if action == RetainedCallerAction::Observe {
                let expected = match head {
                    "hold_zero_pause" => 35,
                    "hold_chain" => 53,
                    _ => 4132,
                };
                let Some(erly_etf::Term::Tuple(observed)) = &native.observation else {
                    panic!("real recursive frame observer result: {native:?}");
                };
                let size = match observed[0] {
                    erly_etf::Term::SmallInteger(size) => i64::from(size),
                    erly_etf::Term::Integer(size) => i64::from(size),
                    _ => panic!("scalar stack size: {native:?}"),
                };
                assert_eq!(size, expected, "{native:?}");
            }
            if action == RetainedCallerAction::Return && matches!(head, "hold" | "hold_zero") {
                assert_eq!(native.published_external_parents, 0, "{native:?}");
                assert_eq!(native.recollected_parents, 0, "{native:?}");
            }
            if head == "hold_chain" {
                assert!(
                    native.ready_transfers > 0,
                    "actual ready opaque-bank transfer: {native:?}"
                );
                assert_eq!(native.ready_refusals, 0, "{native:?}");
            }
            if action != RetainedCallerAction::Cancel {
                native.assert_same_semantic_reductions(&control);
            }
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_recursive_external_banks_survive_moving_gc() {
        for head in ["hold_pause", "hold_zero_pause", "hold_native", "hold_chain"] {
            for action in [RetainedCallerAction::MinorGc, RetainedCallerAction::MajorGc] {
                let native = real_scheduler_retained_external_from(
                    true,
                    "jit_retained_recursive",
                    head,
                    action,
                );
                let control = real_scheduler_retained_external_from(
                    false,
                    "jit_retained_recursive",
                    head,
                    action,
                );
                assert_eq!(native.outcome, control.outcome, "{head}");
                assert_eq!(native.observation, control.observation, "{head}");
                if head == "hold_chain" {
                    assert!(
                        native.ready_transfers > 0,
                        "actual ready opaque-bank transfer: {native:?}"
                    );
                    assert_eq!(native.ready_refusals, 0, "{native:?}");
                    native.assert_same_semantic_reductions(&control);
                }
            }
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_recursive_external_untraced_nested_native_refills() {
        let native = real_scheduler_retained_external_from(
            true,
            "jit_retained_recursive",
            "hold_native",
            RetainedCallerAction::QuietReturn,
        );
        let control = real_scheduler_retained_external_from(
            false,
            "jit_retained_recursive",
            "hold_native",
            RetainedCallerAction::QuietReturn,
        );
        assert_eq!(native.outcome, control.outcome);
        assert!(
            native.retained_calls > 0 && native.retained_parents > 0,
            "{native:?}"
        );
        assert_eq!(native.published_external_parents, 0, "{native:?}");
        assert_eq!(native.recollected_parents, 0, "{native:?}");
        let nested = native
            .nested_execution
            .expect("actual nested native observation");
        assert!(nested.calls > 0 && nested.quiet_refills > 0, "{nested:?}");
        assert!(
            nested.quiet_refill_parent_records > 0,
            "real same-loan quiet refills retain nonempty recursive parents: {nested:?}"
        );
        assert!(
            native.max_owned_controls > 0 && native.max_owned_controls <= 4,
            "{native:?}"
        );
        native.assert_same_semantic_reductions(&control);
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_ready_signal_publication_frontier() {
        let run = |native| {
            real_scheduler_retained_external_from(
                native,
                "jit_retained_recursive",
                "hold_chain",
                RetainedCallerAction::SignalFrontier,
            )
        };
        let native = run(true);
        let control = run(false);
        // This normal exit arrives after ordinary call admission, which has
        // no paid-source receipt. Both paths retain it until a later ordinary
        // signal boundary; the ready path must first refuse without a debit.
        assert_eq!(control.signal_pending_at_pause, Some(1), "{control:?}");
        assert_eq!(
            native.signal_pending_at_pause,
            control.signal_pending_at_pause
        );
        assert_eq!(native.signal_banks_at_pause, Some((0, 0, 0)), "{native:?}");
        assert_eq!(native.signal_publications, 1, "{native:?}");
        assert_eq!(control.signal_publications, 1, "{control:?}");
        assert_eq!(
            native.ready_transfers, 0,
            "pending control precedes callee entry: {native:?}"
        );
        assert_eq!(native.ready_refusals, 1, "{native:?}");
        assert_eq!(native.refused_candidate_entries, 0, "{native:?}");
        assert_eq!(native.refused_candidate_retirements, 1, "{native:?}");
        assert_eq!(native.ready_boundary.unwrap().interpreter_callsite_hits, 1);
        assert_eq!(control.ready_boundary.unwrap().interpreter_callsite_hits, 1);
        assert_eq!(native.outcome, control.outcome);
        assert_eq!(native.observation, control.observation);
        let Some(erly_etf::Term::Tuple(observed)) = &native.observation else {
            panic!("real stack: {native:?}");
        };
        assert!(matches!(
            observed[0],
            erly_etf::Term::SmallInteger(53) | erly_etf::Term::Integer(53)
        ));
        native.assert_same_semantic_reductions(&control);
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_ready_trace_publication_frontier() {
        let native = real_scheduler_retained_external_from(
            true,
            "jit_retained_recursive",
            "hold_chain",
            RetainedCallerAction::TraceFrontier,
        );
        let control = real_scheduler_retained_external_from(
            false,
            "jit_retained_recursive",
            "hold_chain",
            RetainedCallerAction::TraceFrontier,
        );
        assert_eq!(native.trace_publications, 1, "{native:?}");
        assert_eq!(control.trace_publications, 1, "{control:?}");
        assert_eq!(
            native.ready_transfers, 1,
            "the admitted ready edge commits: {native:?}"
        );
        assert_eq!(native.ready_refusals, 0, "{native:?}");
        assert_eq!(native.ready_boundary.unwrap().interpreter_callsite_hits, 0);
        assert_eq!(control.ready_boundary.unwrap().interpreter_callsite_hits, 1);
        assert_eq!(
            native.traced_callee_calls, 8,
            "subsequent admissions observe publication"
        );
        assert_eq!(native.traced_callee_calls, control.traced_callee_calls);
        assert_eq!(native.outcome, control.outcome);
        assert_eq!(native.observation, control.observation);
        let Some(erly_etf::Term::Tuple(observed)) = &native.observation else {
            panic!("real stack: {native:?}");
        };
        assert!(matches!(
            observed[0],
            erly_etf::Term::SmallInteger(53) | erly_etf::Term::Integer(53)
        ));
        native.assert_same_semantic_reductions(&control);
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_recursive_pending_epoch_preserves_older_frames() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        otp.require_canonical_beam().expect("canonical OTP runtime");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dreamvm-test-fixtures/fixtures");
        let eval = r#"code:add_patha("$FIXTURES"),
            {module,jit_retained_recursive}=code:ensure_loaded(jit_retained_recursive),
            {module,jit_retained_recursive_callee}=code:ensure_loaded(jit_retained_recursive_callee),
            {module,jit_retained_external_target}=code:ensure_loaded(jit_retained_external_target),
            T={kept,{73},binary:copy(<<90>>,64)},
            Wait=fun W(_,0)->erlang:error(wait_timeout); W(P,N)->
                case process_info(P,status) of {status,waiting}->ok;
                    _->receive after 1->W(P,N-1) end end end,
            P=spawn(jit_retained_recursive,hold_chain,[16,T]),R=monitor(process,P),
            ok=Wait(P,1000),{stack_size,53}=process_info(P,stack_size),P!continue,
            receive {'DOWN',R,process,P,normal}->ok
                after 1000->erlang:error(exit_timeout) end,
            Parent=self(),spawn(fun()->ok=Wait(Parent,1000),Parent!continue end),
            T=jit_retained_recursive:hold_chain(16,T),
            io:format("pending_splice_oracle_ok~n"),halt()."#
            .replace("$FIXTURES", &fixtures.display().to_string());
        let output = std::process::Command::new(otp.executable("erl").unwrap())
            .args(["+S", "1:1", "+A", "0", "-noshell", "-eval", &eval])
            .output()
            .expect("run pinned pending-caller splice oracle");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "pending_splice_oracle_ok"
        );
        let native = real_scheduler_retained_external_from(
            true,
            "jit_retained_recursive",
            "hold_chain",
            RetainedCallerAction::PendingEpoch,
        );
        let control = real_scheduler_retained_external_from(
            false,
            "jit_retained_recursive",
            "hold_chain",
            RetainedCallerAction::PendingEpoch,
        );
        assert_eq!(
            (
                native.epoch_changes,
                native.epoch_banks,
                native.epoch_parents
            ),
            (1, 2, 24),
            "{native:?}"
        );
        assert!(
            native.ready_transfers > 0,
            "actual ready A to native B: {native:?}"
        );
        assert_eq!(native.ready_refusals, 0, "{native:?}");
        assert_eq!(native.outcome, control.outcome);
        assert_eq!(native.observation, control.observation);
        let Some(erly_etf::Term::Tuple(observed)) = &native.observation else {
            panic!("real canonical frame observation: {native:?}");
        };
        let size = match observed[0] {
            erly_etf::Term::SmallInteger(size) => i64::from(size),
            erly_etf::Term::Integer(size) => i64::from(size),
            _ => panic!("scalar stack size: {native:?}"),
        };
        assert_eq!(
            size, 53,
            "the exact pinned-OTP A16/B8 stack extent survives"
        );
        native.assert_same_semantic_reductions(&control);

        // The actual bound B candidate exists before A's source is paid.
        // Epoch invalidation must retire it, then dispatch that same unpaid
        // A call once through the original path without entering the candidate.
        let refused = real_scheduler_retained_external_from(
            true,
            "jit_retained_recursive",
            "hold_chain",
            RetainedCallerAction::CandidateEpoch,
        );
        let ordinary = real_scheduler_retained_external_from(
            false,
            "jit_retained_recursive",
            "hold_chain",
            RetainedCallerAction::CandidateEpoch,
        );
        assert_eq!(refused.candidate_epoch_changes, 1, "{refused:?}");
        assert_eq!(refused.ready_refusals, 1, "{refused:?}");
        assert_eq!(refused.refused_candidate_entries, 0, "{refused:?}");
        assert_eq!(refused.refused_candidate_retirements, 1, "{refused:?}");
        assert_eq!(
            refused.ready_boundary.unwrap().interpreter_callsite_hits,
            1,
            "the original unpaid A source dispatches once"
        );
        assert_eq!(refused.outcome, ordinary.outcome);
        assert_eq!(refused.observation, ordinary.observation);
        assert_eq!(
            refused.observation, native.observation,
            "the original A16/B8 stack survives"
        );
        refused.assert_same_semantic_reductions(&ordinary);
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_retained_recursive_external_parent_capacity_refusal() {
        let native = real_scheduler_retained_external_with_capacity(
            true,
            "jit_retained_recursive",
            "hold_zero",
            RetainedCallerAction::Return,
            1,
        );
        let control = real_scheduler_retained_external_from(
            false,
            "jit_retained_recursive",
            "hold_zero",
            RetainedCallerAction::Return,
        );
        assert!(native.parent_capacity_refusals > 0, "{native:?}");
        assert_eq!(
            native.maximum_parent_capacity, 1,
            "configured recursive bank bound remains: {native:?}"
        );
        assert_eq!(native.outcome, control.outcome);
        native.assert_same_semantic_reductions(&control);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[derive(Clone, Copy)]
    enum FrozenParentCollection {
        None,
        Descending(dreamvm_process::GcRequest),
        Unwinding(dreamvm_process::GcRequest),
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FixtureRootGeneration {
        Young,
        Old,
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    fn fixture_root_generation(
        heap: &dreamvm_process::ProcessHeapObservation,
    ) -> FixtureRootGeneration {
        let old_len = heap.gc_info.old_heap_size;
        let young_len = heap
            .live_words
            .checked_sub(old_len)
            .expect("selected generation stocks sum to the complete occupied words");
        match (young_len, old_len) {
            (young, 0) if young > 0 => FixtureRootGeneration::Young,
            (0, old) if old > 0 => FixtureRootGeneration::Old,
            _ => panic!(
                "the controlled fixture root must occupy exactly one direct generation: \
                 young_len={young_len}, old_len={old_len}"
            ),
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    fn real_scheduler_opaque_parent_term(
        native_capacity: Option<usize>,
        collect: FrozenParentCollection,
    ) -> execution_word_invocation::observation::Counts {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module = lowered_fixture_module("rec_hold", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = if native_capacity.is_some() {
            let plan = production_plan(&bifs);
            let (construction, provider) =
                execution_word_invocation::build_selected_integer((*plan).clone());
            let service = provider.upgrade().expect("original service owner");
            let request = if matches!(collect, FrozenParentCollection::Unwinding(_)) {
                let head = module
                    .resolve_exported_function(&erly_symbols::Atom::known("hold_unwind"), 2)
                    .expect("the committed unwind entry");
                service.request_integer_head(&module, head, 2, &bifs, declaration(plan.limits()))
            } else {
                service.request_module(&module, &bifs, declaration(plan.limits()))
            };
            let waiter = match request {
                NativeTextRequest::Pending(waiter) => waiter,
                NativeTextRequest::Bypass(terminal) => {
                    panic!("real opaque parent must prepare native text: {terminal:?}")
                }
                NativeTextRequest::Owned => panic!("cold preparation must supply its waiter"),
            };
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
            drop(service);
            Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("selected original runtime")
        } else {
            Scheduler::with_environment(dreamvm_atom_table::AtomTable::default(), bifs, environment)
                .expect("independent interpreter runtime")
        };
        let activated = scheduler
            .activate_portable_module(module)
            .expect("real exact-generation activation");
        let expected = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("kept")),
            erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(73)]),
            erly_etf::Term::Binary(vec![0x5a; 64]),
        ]);
        let (head, depth) = if matches!(collect, FrozenParentCollection::Unwinding(_)) {
            ("hold_unwind", 224)
        } else {
            ("hold", 20000)
        };
        let function = scheduler.atom_table().intern(head).expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                function,
                &[erly_etf::Term::Integer(depth), expected.clone()],
            )
            .expect("original heap-backed argument cohort");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original runtime process");
        execution_word_invocation::observation::begin(source, native_capacity.unwrap_or(256));
        let mut interrupt_before = 0;
        if let FrozenParentCollection::Descending(mode) | FrozenParentCollection::Unwinding(mode) =
            collect
        {
            // Actual schedule tracing requires a physical boundary at each
            // reduction turn, so the first retained parent cannot disappear
            // inside a quiet refill before the GC request is posted.
            scheduler
                .test_with_resident_mut_preserving_membership(&pid, |process| {
                    process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
                })
                .expect("the traced rec_hold source remains seated");
            let mut descending_y0 = false;
            let mut stopped = false;
            let mut frozen_sites = Vec::new();
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, _, _) | RunResult::Exception(owner, _)
                        if owner == pid =>
                    {
                        panic!(
                            "opaque parent returned before selected freeze: sites={frozen_sites:?}, descending={descending_y0}, native={:?}",
                            execution_word_invocation::observation::snapshot()
                        )
                    }
                    _ => {}
                }
                if execution_word_invocation::observation::snapshot().exits[1] > 0
                    && let Some((frame_words, live_y, ip, y0)) =
                        scheduler.test_frozen_native_integer_current_y0(&pid)
                {
                    if frozen_sites.last() != Some(&(frame_words, live_y, ip)) {
                        frozen_sites.push((frame_words, live_y, ip));
                    }
                    if frame_words > 0
                        && scheduler.test_frozen_native_integer_parent_word(&pid) == Some(y0)
                    {
                        descending_y0 = true;
                    }
                    if matches!(collect, FrozenParentCollection::Descending(_))
                        || (descending_y0 && live_y & 1 == 0)
                    {
                        if matches!(collect, FrozenParentCollection::Unwinding(_)) {
                            assert_eq!(
                                y0,
                                dreamvm_term::execution_word_proof().non_value(),
                                "the inactive unwind Y0 cannot retain an old heap word"
                            );
                            assert!(
                                scheduler
                                    .test_frozen_native_integer_parent_word(&pid)
                                    .is_some(),
                                "the unwind still retains a live opaque parent"
                            );
                        }
                        stopped = true;
                        break;
                    }
                }
            }
            let before = execution_word_invocation::observation::snapshot();
            assert!(
                stopped && before.exits[1] > 0,
                "actual native budget yield at the requested frame site: {before:?}"
            );
            if matches!(collect, FrozenParentCollection::Unwinding(_)) {
                assert!(descending_y0, "an earlier frozen descent owns opaque Y0");
            }
            let frozen_parent = scheduler
                .test_frozen_native_integer_parent_word(&pid)
                .expect("real yield retains the opaque parent in the typed bank");
            let wedge = scheduler.render_process_snapshot();
            let expected_callers = if matches!(collect, FrozenParentCollection::Unwinding(_)) {
                "callers=rec_hold:spin_unwind/2 <- rec_hold:spin_unwind/2".to_owned()
            } else {
                format!("callers=rec_hold:{head}/2 <- rec_hold:{head}/2")
            };
            assert!(
                wedge.contains(&expected_callers),
                "stopped diagnostic renders frozen native parents before canonical callers: {wedge}"
            );
            let heap_before = scheduler
                .test_selected_process_heap_observation(&pid)
                .expect("the frozen parent belongs to the selected process heap");
            let parent_generation = fixture_root_generation(&heap_before);
            let collections = scheduler.vm_registries().gc_accounting.totals().0;
            match mode {
                dreamvm_process::GcRequest::Major => {
                    assert!(scheduler.test_request_major_gc(&pid, &pid, 97003));
                }
                dreamvm_process::GcRequest::Minor => {
                    assert!(scheduler.test_request_minor_gc(&pid, &pid, 97004));
                }
            }
            let mut collected = false;
            for _ in 0..1000 {
                scheduler.run_one();
                assert_eq!(
                    execution_word_invocation::observation::snapshot().resumes,
                    before.resumes,
                    "moving collection precedes native reentry"
                );
                if scheduler.vm_registries().gc_accounting.totals().0 > collections {
                    collected = true;
                    break;
                }
            }
            assert!(
                collected,
                "the original complete root inventory is collected"
            );
            let heap_after = scheduler
                .test_selected_process_heap_observation(&pid)
                .expect("the collected process remains seated");
            if mode == dreamvm_process::GcRequest::Minor {
                assert!(
                    heap_after.minor_gcs > heap_before.minor_gcs,
                    "the requested pass is a minor collection, not a full sweep"
                );
            }
            let rewritten_parent = scheduler
                .test_frozen_native_integer_parent_word(&pid)
                .expect("moving GC preserves the frozen bank before native reentry");
            match (mode, parent_generation) {
                (dreamvm_process::GcRequest::Major, _) => assert_ne!(
                    rewritten_parent, frozen_parent,
                    "Major GC rewrites the actual opaque parent slot while native control is frozen"
                ),
                (dreamvm_process::GcRequest::Minor, FixtureRootGeneration::Old) => assert_eq!(
                    rewritten_parent, frozen_parent,
                    "Minor GC preserves the actual Old opaque parent slot while native control is frozen"
                ),
                (dreamvm_process::GcRequest::Minor, FixtureRootGeneration::Young) => assert_ne!(
                    rewritten_parent, frozen_parent,
                    "Minor GC rewrites the actual Young opaque parent slot while native control is frozen"
                ),
            }
            if matches!(collect, FrozenParentCollection::Unwinding(_))
                && mode == dreamvm_process::GcRequest::Minor
            {
                assert_eq!(
                    parent_generation,
                    FixtureRootGeneration::Young,
                    "the existing shallow unwind fixture retains a Young root for Minor movement"
                );
            }
            if matches!(collect, FrozenParentCollection::Unwinding(_)) {
                interrupt_before = before.exits[2];
                scheduler.test_trace_code_barrier();
            }
        }
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("original tuple result"),
                        expected
                    );
                    let counts = execution_word_invocation::observation::snapshot();
                    if matches!(collect, FrozenParentCollection::Unwinding(_)) {
                        assert!(
                            counts.exits[2] > interrupt_before,
                            "code barrier deopts the frozen unwind"
                        );
                    }
                    return counts;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("opaque parent raised {error:?}")
                }
                _ => {}
            }
        }
        panic!("opaque parent did not finish within its ordinary slot bound");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    fn real_scheduler_spinning_inspection(native: bool, target_function: &str) -> erly_etf::Term {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module = lowered_fixture_module("debugger_inspection_probe", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real committed loop source"),
        };
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = if native {
            let plan = production_plan(&bifs);
            let (construction, provider) =
                execution_word_invocation::build_selected((*plan).clone());
            let service = provider.upgrade().expect("original native service");
            let NativeTextRequest::Pending(waiter) =
                service.request_module(&module, &bifs, declaration(plan.limits()))
            else {
                panic!("cold committed loop must retain its original preparation waiter");
            };
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
            drop(service);
            Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("original native runtime")
        } else {
            Scheduler::with_environment(dreamvm_atom_table::AtomTable::default(), bifs, environment)
                .expect("independent interpreter control")
        };
        scheduler.vm_registries().set_debugger_enabled(true);
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original generation");
        let function = scheduler
            .atom_table()
            .intern(target_function)
            .expect("real loop entry");
        let entry = scheduler
            .prepare_selected_direct_entry(
                function,
                &[erly_etf::Term::Integer(-7), erly_etf::Term::SmallInteger(0)],
            )
            .expect("original loop arguments");
        let target = scheduler
            .try_spawn_activated_boot_driver(Arc::clone(&activated), entry)
            .expect("original target");
        if native && target_function == "native_spin" {
            scheduler
                .test_with_resident_mut_preserving_membership(&target, |process| {
                    process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
                })
                .expect("selected target remains resident");
        }
        execution_word_invocation::observation::begin(source, 256);
        let mut witnessed = false;
        for _ in 0..1000 {
            let result = scheduler.run_one();
            let counts = execution_word_invocation::observation::snapshot();
            if native {
                let stop = if target_function == "external_spin" {
                    3
                } else {
                    1
                };
                if counts.calls > 0 && counts.exits[stop] > 0 {
                    if target_function == "native_spin" {
                        assert!(
                            scheduler.test_frozen_native_integer_bank_pending(&target),
                            "the real debugger must inspect a frozen native bank"
                        );
                    }
                    witnessed = true;
                    break;
                }
            } else if matches!(result, RunResult::Yielded(ref pid) if pid == &target) {
                assert_eq!(counts.calls, 0);
                witnessed = true;
                break;
            }
            assert!(
                !matches!(result, RunResult::Exited(ref pid, _, _) | RunResult::Exception(ref pid, _) if pid == &target),
                "original loop exited before inspection"
            );
        }
        assert!(
            witnessed,
            "actual selected execution before requester admission: {:?}",
            execution_word_invocation::observation::snapshot()
        );

        // Only the target existed while the native invocation was witnessed.
        // The real BEAM requester now performs ordinary suspend/query/kill.
        let function = scheduler
            .atom_table()
            .intern(match target_function {
                "spin" => "inspect_spinning",
                "external_spin" => "inspect_external_spinning",
                "native_spin" => "inspect_native_spinning",
                _ => panic!("a qualified real inspection entry"),
            })
            .expect("requester entry");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Pid(target.to_erly())])
            .expect("original target identity");
        let requester = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original requester");
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == requester => {
                    return dreamvm_etf::owned_to_etf(value).expect("complete inspection report");
                }
                RunResult::Exception(pid, error) if pid == requester => {
                    let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = error
                    else {
                        panic!("{target_function}, native={native}: {error:?}");
                    };
                    let (_, _, reason, trace) = exception.into_parts();
                    panic!(
                        "{target_function}, native={native}: {:?}, {:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(trace)
                    );
                }
                RunResult::Drained => scheduler.park_for_io_public(1),
                _ => {}
            }
        }
        panic!("original inspection and killed receipt did not complete");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_loop_inspection_matches_interpreter() {
        use erly_etf::Term;
        let atom = |name| Term::Atom(erly_symbols::Atom::known(name));
        let list = |elements| Term::List {
            elements,
            tail: Box::new(Term::Nil),
        };
        let expected = |function, line| {
            let coordinate = |ordinal| {
                Term::Map(vec![
                    (
                        atom("code"),
                        Term::Tuple(vec![atom("opaque"), Term::SmallInteger(ordinal)]),
                    ),
                    (atom("slots"), Term::Nil),
                ])
            };
            Term::Tuple(vec![
                Term::SmallInteger(2),
                list(vec![
                    Term::Tuple(vec![atom("value"), Term::Integer(-7)]),
                    Term::Tuple(vec![atom("value"), atom("counter")]),
                ]),
                list(vec![
                    Term::Tuple(vec![
                        Term::SmallInteger(1),
                        list(vec![
                            Term::Tuple(vec![
                                atom("function"),
                                Term::Tuple(vec![
                                    atom("debugger_inspection_probe"),
                                    atom(function),
                                    Term::SmallInteger(2),
                                ]),
                            ]),
                            Term::Tuple(vec![atom("line"), Term::Integer(line)]),
                        ]),
                        coordinate(1),
                    ]),
                    Term::Tuple(vec![
                        Term::SmallInteger(0),
                        atom("<terminate process normally>"),
                        coordinate(0),
                    ]),
                ]),
                atom("killed"),
            ])
        };
        assert_eq!(
            real_scheduler_spinning_inspection(false, "spin"),
            expected("spin", 257)
        );
        let expected_native = expected("native_spin", 316);
        assert_eq!(
            real_scheduler_spinning_inspection(false, "native_spin"),
            expected_native
        );
        assert_eq!(
            real_scheduler_spinning_inspection(true, "native_spin"),
            expected_native
        );
        let expected_external = expected("external_spin", 380);
        assert_eq!(
            real_scheduler_spinning_inspection(false, "external_spin"),
            expected_external
        );
        assert_eq!(
            real_scheduler_spinning_inspection(true, "external_spin"),
            expected_external
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_opaque_parent_survives_yield_and_major_gc() {
        let counts = real_scheduler_opaque_parent_term(
            Some(4096),
            FrozenParentCollection::Descending(dreamvm_process::GcRequest::Major),
        );
        assert!(counts.calls > 0 && counts.exits[1] > 0 && counts.resumes > 0);
        assert_eq!(counts.exits[4], 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_opaque_parent_survives_yield_and_minor_gc() {
        let counts = real_scheduler_opaque_parent_term(
            Some(4096),
            FrozenParentCollection::Descending(dreamvm_process::GcRequest::Minor),
        );
        assert!(counts.calls > 0 && counts.exits[1] > 0 && counts.resumes > 0);
        assert_eq!(counts.exits[4], 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_opaque_parent_unwind_yield_gc_deopts_after_rewrite() {
        let counts = real_scheduler_opaque_parent_term(
            Some(4096),
            FrozenParentCollection::Unwinding(dreamvm_process::GcRequest::Major),
        );
        assert!(counts.calls > 0 && counts.exits[1] > 0 && counts.resumes > 0);
        assert!(counts.exits[2] > 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_opaque_parent_unwind_yield_minor_gc_deopts_after_rewrite() {
        let counts = real_scheduler_opaque_parent_term(
            Some(4096),
            FrozenParentCollection::Unwinding(dreamvm_process::GcRequest::Minor),
        );
        assert!(counts.calls > 0 && counts.exits[1] > 0 && counts.resumes > 0);
        assert!(counts.exits[2] > 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_opaque_parent_capacity_deopt_matches_interpreter() {
        let counts = real_scheduler_opaque_parent_term(Some(1), FrozenParentCollection::None);
        assert!(
            counts.calls > 0 && counts.exits[3] > 0,
            "actual capacity deopt: {counts:?}"
        );
        assert_eq!(counts.exits[4], 0);
        let interpreter = real_scheduler_opaque_parent_term(None, FrozenParentCollection::None);
        assert_eq!(
            interpreter.calls, 0,
            "the independent control executes no native text"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    // This real BEAM law uses host direct entry into a private function.
    // It qualifies native overflow deopt, not exported OTP entry behavior.
    fn real_scheduler_tailchain_overflow() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("jit_tailchain", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        {
            let callable = scheduler
                .code_server()
                .admit_current_module(activated.module().module_name())
                .expect("original callable for readiness");
            let service = provider.upgrade().expect("original paired service");
            let ping = activated
                .module()
                .resolve_function(&erly_symbols::Atom::known("ping"), 2)
                .expect("canonical eligible head");
            let pong = activated
                .module()
                .resolve_function(&erly_symbols::Atom::known("pong"), 2)
                .expect("eligible non-head SCC member");
            assert!(service.integer_entry_ready(&callable, ping, 2));
            assert!(!service.integer_entry_ready(&callable, pong, 2));
            assert!(!service.integer_entry_ready(&callable, ping, 1));
        }
        let function = scheduler.atom_table().intern("pong").expect("pong atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                function,
                &[
                    erly_etf::Term::Integer(2),
                    erly_etf::Term::BigInt(erly_etf::BigInt {
                        sign: erly_etf::Sign::Positive,
                        digits: ((dreamvm_term::fixnum::FIXNUM_MAX - 1) as u64)
                            .to_le_bytes()
                            .to_vec(),
                    }),
                ],
            )
            .expect("original direct entry");
        let pid = scheduler.spawn_activated_module(activated, entry, Default::default());
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    let actual =
                        dreamvm_etf::owned_to_etf(value).expect("original selected result");
                    assert_eq!(
                        actual,
                        erly_etf::Term::BigInt(erly_etf::BigInt {
                            sign: erly_etf::Sign::Positive,
                            digits: ((dreamvm_term::fixnum::FIXNUM_MAX + 1) as u64)
                                .to_le_bytes()
                                .to_vec()
                        })
                    );
                    let counts = execution_word_invocation::observation::snapshot();
                    assert!(counts.calls > 0, "actual generated call: {counts:?}");
                    assert!(counts.exits[3] > 0, "actual overflow deopt: {counts:?}");
                    assert_eq!(counts.exits[4], 0);
                    return;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real native fib raised {error:?}")
                }
                _ => {}
            }
        }
        panic!("real native fib did not finish within its bounded scheduler steps")
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn real_scheduler_default_integer_append_tracks_operands_and_falls_back() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("callext_bif_loop", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real append fixture source"),
        };
        let head = module
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run")
            })
            .expect("real exported append loop head");
        let change_head = module
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run_change")
            })
            .expect("real exported operand-changing append loop head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("original append loop entry");
        let change_entry_ip = *module
            .label_offsets
            .get(&change_head.entry)
            .expect("original operand-changing loop entry");
        let arity = head.arity;
        let (run_start, run_end) = crate::compiler::function_instruction_range(&module, head);
        let append_offset = (run_start..run_end)
            .find(|offset| {
                matches!(&module.instructions[*offset], dreamvm_ir::Instruction::CallExt { dest, .. }
                    if module.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                        && module.atom_image.get(dest.function).unwrap().as_str() == "++"
                        && dest.arity == 2)
            })
            .expect("original append CallExt source");
        let (change_start, change_end) =
            crate::compiler::function_instruction_range(&module, change_head);
        let change_append_offset = (change_start..change_end)
            .find(|offset| {
                matches!(&module.instructions[*offset], dreamvm_ir::Instruction::CallExt { dest, .. }
                    if module.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                        && module.atom_image.get(dest.function).unwrap().as_str() == "++"
                        && dest.arity == 2)
            })
            .expect("original operand-changing append CallExt source");

        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider.upgrade().expect("original integer service owner");
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("ordinary default integer product scheduler");
        let interpreter_module = Arc::clone(&module);
        let activated = scheduler
            .activate_portable_module(Arc::clone(&module))
            .expect("ordinary append module publication");
        let run = scheduler.atom_table().intern("run").expect("run atom");
        // This fixture wrapper reaches the ready loop head through an
        // ordinary local call.
        let call_run = scheduler
            .atom_table()
            .intern("call_run")
            .expect("call_run atom");
        let singleton = Term::List {
            elements: vec![Term::SmallInteger(0)],
            tail: Box::new(Term::Nil),
        };
        let initially_ready = {
            let callable = scheduler
                .code_server()
                .admit_current_module(&Atom::known("callext_bif_loop"))
                .expect("ordinary activated append generation");
            service.integer_entry_ready(&callable, entry_ip, arity)
        };
        assert!(!initially_ready, "the fixture is not prebuilt by the test");

        // Each ordinary direct entry is one real cold observation. Exercise
        // the append edge while reaching the existing nomination threshold.
        let mut ready = false;
        for _ in 0..INTEGER_COLD_OBSERVATIONS {
            let warmup = scheduler
                .prepare_selected_direct_entry(run.clone(), &[Term::Integer(1), singleton.clone()])
                .expect("ordinary warmup entry");
            let warmup_pid = scheduler
                .try_spawn_activated_boot_driver(Arc::clone(&activated), warmup)
                .expect("ordinary warmup process");
            execution_word_invocation::observation::begin_forward(source, append_offset);
            let mut warmup_result = None;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == warmup_pid =>
                    {
                        warmup_result =
                            Some(dreamvm_etf::owned_to_etf(value).expect("warmup result"));
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == warmup_pid => {
                        panic!("real integer nomination warmup raised: {error:?}")
                    }
                    _ => {}
                }
            }
            assert_eq!(
                warmup_result.expect("ordinary warmup completes"),
                singleton,
                "the warmup preserves the input list"
            );
            ready = {
                let callable = scheduler
                    .code_server()
                    .admit_current_module(&Atom::known("callext_bif_loop"))
                    .expect("ordinary activated append generation");
                service.integer_entry_ready(&callable, entry_ip, arity)
            };
            if ready {
                break;
            }
        }

        if !ready {
            let build_pending = {
                let state = lock(&service.inner.state);
                state
                    .find_integer_head(source, entry_ip, arity)
                    .is_some_and(|slot| {
                        matches!(&state.entry(slot).state, EntryState::Building { .. })
                    })
            };
            ready = {
                let callable = scheduler
                    .code_server()
                    .admit_current_module(&Atom::known("callext_bif_loop"))
                    .expect("ordinary activated append generation");
                service.integer_entry_ready(&callable, entry_ip, arity)
            };
            assert!(
                ready || build_pending,
                "ordinary Scheduler nomination admits the selected worker build"
            );
        }

        // Only the queued worker's publication may consume this bounded wait.
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !ready {
            ready = {
                let callable = scheduler
                    .code_server()
                    .admit_current_module(&Atom::known("callext_bif_loop"))
                    .expect("ordinary activated append generation");
                service.integer_entry_ready(&callable, entry_ip, arity)
            };
            if !ready && Instant::now() >= ready_deadline {
                let state = lock(&service.inner.state);
                let cold = state
                    .cold_entries
                    .iter()
                    .flatten()
                    .find(|row| {
                        row.source == source && row.entry_ip == entry_ip && row.arity == arity
                    })
                    .map(|row| {
                        let policy = match row.policy {
                            ColdEntryPolicy::Observing => "observing",
                            ColdEntryPolicy::UnsupportedHead => "unsupported-head",
                            ColdEntryPolicy::Pending => "pending",
                            ColdEntryPolicy::InterpreterOnly => "interpreter-only",
                            ColdEntryPolicy::NoDefinitions => "no-definitions",
                        };
                        (row.count, policy)
                    });
                let entry = state
                    .find_integer_head(source, entry_ip, arity)
                    .map(|index| match &state.entry(index).state {
                        EntryState::Building { .. } => "building",
                        EntryState::Owned { .. } => "owned",
                    });
                panic!(
                    "ordinary Scheduler nomination did not publish the default integer head: lifecycle={:?}, counters={:?}, entry={entry:?}, cold={cold:?}",
                    state.lifecycle, state.counters
                );
            }
            if !ready {
                std::thread::yield_now();
            }
        }

        let call_change = scheduler
            .atom_table()
            .intern("call_change")
            .expect("call_change atom");
        let change_function = scheduler
            .atom_table()
            .intern("run_change")
            .expect("run_change atom");
        let mut change_ready = {
            let callable = scheduler
                .code_server()
                .admit_current_module(&Atom::known("callext_bif_loop"))
                .expect("ordinary activated append generation");
            service.integer_entry_ready(&callable, change_entry_ip, arity)
        };
        for _ in 0..INTEGER_COLD_OBSERVATIONS {
            if change_ready {
                break;
            }
            let warmup = scheduler
                .prepare_selected_direct_entry(
                    change_function.clone(),
                    &[Term::Integer(1), singleton.clone()],
                )
                .expect("ordinary operand-changing warmup entry");
            let warmup_pid = scheduler
                .try_spawn_activated_boot_driver(Arc::clone(&activated), warmup)
                .expect("ordinary operand-changing warmup process");
            execution_word_invocation::observation::begin_forward(source, change_append_offset);
            let mut warmup_result = None;
            for _ in 0..10000 {
                match scheduler.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == warmup_pid =>
                    {
                        warmup_result =
                            Some(dreamvm_etf::owned_to_etf(value).expect("warmup result"));
                        break;
                    }
                    RunResult::Exception(owner, error) if owner == warmup_pid => {
                        panic!("real operand-changing nomination warmup raised: {error:?}")
                    }
                    _ => {}
                }
            }
            assert_eq!(
                warmup_result.expect("ordinary operand-changing warmup completes"),
                singleton,
                "the right-argument warmup preserves its accumulator"
            );
            change_ready = {
                let callable = scheduler
                    .code_server()
                    .admit_current_module(&Atom::known("callext_bif_loop"))
                    .expect("ordinary activated append generation");
                service.integer_entry_ready(&callable, change_entry_ip, arity)
            };
        }
        if !change_ready {
            let build_pending = {
                let state = lock(&service.inner.state);
                state
                    .find_integer_head(source, change_entry_ip, arity)
                    .is_some_and(|slot| {
                        matches!(&state.entry(slot).state, EntryState::Building { .. })
                    })
            };
            assert!(
                change_ready || build_pending,
                "ordinary Scheduler nomination admits the operand-changing worker build"
            );
            let change_deadline = Instant::now() + Duration::from_secs(5);
            while !change_ready {
                change_ready = {
                    let callable = scheduler
                        .code_server()
                        .admit_current_module(&Atom::known("callext_bif_loop"))
                        .expect("ordinary activated append generation");
                    service.integer_entry_ready(&callable, change_entry_ip, arity)
                };
                assert!(
                    change_ready || Instant::now() < change_deadline,
                    "ordinary Scheduler nomination publishes the operand-changing head"
                );
                if !change_ready {
                    std::thread::yield_now();
                }
            }
        }

        let iterations = 4_i32;
        let multiple = Term::List {
            elements: vec![Term::SmallInteger(0), Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        let change_iterations = 3_i32;
        let exact_budget;
        let (native_reductions, fallback_native_reductions, change_native_reductions) = {
            let mut run_case = |function: &dreamvm_term::AtomIndex,
                                forward_offset: usize,
                                iterations: i32,
                                accumulator: &Term| {
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        function.clone(),
                        &[Term::Integer(iterations), accumulator.clone()],
                    )
                    .expect("ordinary append loop entry");
                let pid = scheduler
                    .try_spawn_activated_boot_driver(Arc::clone(&activated), entry)
                    .expect("ordinary append loop process");
                let reductions_before =
                    scheduler.vm_registries().runtime_metrics.reductions_total();
                execution_word_invocation::observation::begin_forward(source, forward_offset);
                let mut result = None;
                for _ in 0..10000 {
                    match scheduler.run_one() {
                        RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                            if owner == pid =>
                        {
                            result = Some(dreamvm_etf::owned_to_etf(value).expect("loop result"));
                            break;
                        }
                        RunResult::Exited(owner, reason, _) if owner == pid => {
                            panic!("real append loop exited abnormally: {reason:?}")
                        }
                        RunResult::Exception(owner, error) if owner == pid => {
                            panic!("real append loop raised: {error:?}")
                        }
                        _ => {}
                    }
                }
                (
                    result.expect("bounded real append loop completes"),
                    execution_word_invocation::observation::snapshot(),
                    scheduler.vm_registries().runtime_metrics.reductions_total()
                        - reductions_before,
                )
            };

            let (actual, forwarded, native_reductions) =
                run_case(&call_run, append_offset, iterations, &singleton);
            assert_eq!(actual, singleton, "append returns the original opaque list");
            assert_eq!(forwarded.forward_projections, 1, "{forwarded:?}");
            assert_eq!(forwarded.forward_source_debits, 1, "{forwarded:?}");
            assert_eq!(forwarded.forward_bif_debits, 0, "{forwarded:?}");
            assert_eq!(forwarded.forward_misses, 0, "{forwarded:?}");
            assert_eq!(forwarded.forward_fallbacks, 0, "{forwarded:?}");
            assert_eq!(forwarded.exits[3], 1, "initial source deopts once");
            assert_eq!(forwarded.exits[0], 1, "generated loop returns once");

            let (actual, change_forwarded, change_reductions) = run_case(
                &call_change,
                change_append_offset,
                change_iterations,
                &singleton,
            );
            assert_eq!(
                actual, singleton,
                "after the left-identity case, right-identity returns its distinct word"
            );
            assert_eq!(
                change_forwarded.forward_projections, 2,
                "{change_forwarded:?}"
            );
            assert_eq!(
                change_forwarded.forward_source_debits, 2,
                "{change_forwarded:?}"
            );
            assert_eq!(
                change_forwarded.forward_bif_debits, 0,
                "{change_forwarded:?}"
            );
            assert_eq!(change_forwarded.forward_misses, 0, "{change_forwarded:?}");
            assert_eq!(
                change_forwarded.forward_fallbacks, 0,
                "{change_forwarded:?}"
            );
            assert_eq!(
                change_forwarded.exits[3], 2,
                "one initial deopt and one changed-word deopt"
            );
            assert_eq!(change_forwarded.exits[0], 1, "generated loop returns once");

            let (actual, fallback, fallback_native_reductions) =
                run_case(&call_run, append_offset, 1, &multiple);
            assert_eq!(actual, multiple, "the original BIF path preserves the list");
            assert_eq!(fallback.forward_projections, 0, "{fallback:?}");
            assert_eq!(fallback.forward_misses, 1, "{fallback:?}");
            assert_eq!(fallback.forward_fallbacks, 1, "{fallback:?}");
            exact_budget = run_case(&call_run, append_offset, 3000, &singleton);
            (
                native_reductions,
                fallback_native_reductions,
                change_reductions,
            )
        };

        let mut interpreter_bifs = BifTable::new();
        interpreter_bifs.extend_process_bif_resolver();
        let interpreter_environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut interpreter = Scheduler::with_environment(
            dreamvm_atom_table::AtomTable::default(),
            interpreter_bifs,
            interpreter_environment,
        )
        .expect("ordinary interpreter control scheduler");
        let interpreter_activated = interpreter
            .activate_portable_module(interpreter_module)
            .expect("interpreter append module publication");
        let interpreter_call_run = interpreter
            .atom_table()
            .intern("call_run")
            .expect("interpreter call_run atom");
        let interpreter_call_change = interpreter
            .atom_table()
            .intern("call_change")
            .expect("interpreter call_change atom");
        let mut run_interpreter_case = |function: &dreamvm_term::AtomIndex,
                                        iterations: i32,
                                        accumulator: &Term| {
            let entry = interpreter
                .prepare_selected_direct_entry(
                    function.clone(),
                    &[Term::Integer(iterations), accumulator.clone()],
                )
                .expect("interpreter append loop entry");
            let pid = interpreter
                .try_spawn_activated_boot_driver(Arc::clone(&interpreter_activated), entry)
                .expect("interpreter append loop process");
            let reductions_before = interpreter
                .vm_registries()
                .runtime_metrics
                .reductions_total();
            let mut result = None;
            for _ in 0..10000 {
                match interpreter.run_one() {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == pid =>
                    {
                        result = Some(dreamvm_etf::owned_to_etf(value).expect("control result"));
                        break;
                    }
                    RunResult::Exited(owner, reason, _) if owner == pid => {
                        panic!("interpreter append loop exited abnormally: {reason:?}")
                    }
                    RunResult::Exception(owner, error) if owner == pid => {
                        panic!("interpreter append loop raised: {error:?}")
                    }
                    _ => {}
                }
            }
            (
                result.expect("bounded interpreter append loop completes"),
                interpreter
                    .vm_registries()
                    .runtime_metrics
                    .reductions_total()
                    - reductions_before,
            )
        };
        let (interpreter_actual, interpreter_reductions) =
            run_interpreter_case(&interpreter_call_run, iterations, &singleton);
        assert_eq!(interpreter_actual, singleton);
        assert_eq!(
            native_reductions, interpreter_reductions,
            "forwarding preserves the whole-call reduction total"
        );
        let (interpreter_actual, interpreter_change_reductions) =
            run_interpreter_case(&interpreter_call_change, change_iterations, &singleton);
        assert_eq!(interpreter_actual, singleton);
        assert_eq!(
            change_native_reductions, interpreter_change_reductions,
            "operand-changing forwarding preserves the whole-call reduction total"
        );
        let (interpreter_actual, interpreter_fallback_reductions) =
            run_interpreter_case(&interpreter_call_run, 1, &multiple);
        assert_eq!(interpreter_actual, multiple);
        assert_eq!(
            fallback_native_reductions, interpreter_fallback_reductions,
            "a declined projection preserves the ordinary fallback reduction total"
        );
        {
            let (actual, boundary, native_reductions) = exact_budget;
            assert_eq!(actual, singleton, "exact-budget refusal preserves output");
            assert!(
                boundary.forward_equal_budget_refusals > 0,
                "the original CallExt reaches exact entry-plus-body debit: {boundary:?}"
            );
            assert!(
                boundary.forward_projections > 0,
                "the equality refusal follows an admitted generated forwarding binding: {boundary:?}"
            );
            assert_eq!(boundary.forward_bif_debits, 0, "{boundary:?}");
            assert_eq!(
                boundary.forward_source_debits,
                i64::try_from(boundary.forward_projections)
                    .expect("bounded exact-budget projection count")
            );
            assert!(
                boundary.forward_fallbacks >= boundary.forward_equal_budget_refusals,
                "each strict equality refusal returns to its original source: {boundary:?}"
            );
            let (interpreter_actual, interpreter_reductions) =
                run_interpreter_case(&interpreter_call_run, 3000, &singleton);
            assert_eq!(interpreter_actual, singleton);
            assert_eq!(
                native_reductions, interpreter_reductions,
                "strict equality refusal preserves whole-call reductions"
            );
        }
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit",
        feature = "test-observability"
    ))]
    #[test]
    fn real_append_dynamic_cost_stays_on_each_original_host_projection() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let fingerprint = bifs.test_use_argument_dependent_append_cost();
        assert_eq!(bifs.abi_fingerprint().unwrap(), fingerprint);
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("callext_bif_loop", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real append fixture source"),
        };
        let head = module
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run_change")
            })
            .expect("real operand-changing append loop head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("operand-changing loop entry");
        let (start, end) = crate::compiler::function_instruction_range(&module, head);
        let append_offset = (start..end)
            .find(|offset| {
                matches!(&module.instructions[*offset], dreamvm_ir::Instruction::CallExt { dest, .. }
                    if module.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                        && module.atom_image.get(dest.function).unwrap().as_str() == "++"
                        && dest.arity == 2)
            })
            .expect("canonical append CallExt source");

        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider.upgrade().expect("selected integer service");
        let waiter = pending(service.request_integer_head(
            &module,
            entry_ip,
            head.arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut native = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("dynamic-cost integer scheduler");
        let activated = native
            .activate_portable_module(Arc::clone(&module))
            .expect("real operand-changing module");
        let callable = native
            .code_server()
            .admit_current_module(&Atom::known("callext_bif_loop"))
            .expect("current append generation");
        assert!(service.integer_entry_ready(&callable, entry_ip, head.arity));

        let singleton = Term::List {
            elements: vec![Term::SmallInteger(0)],
            tail: Box::new(Term::Nil),
        };
        let call_change = native
            .atom_table()
            .intern("call_change")
            .expect("ordinary wrapper atom");
        let native_entry = native
            .prepare_selected_direct_entry(call_change, &[Term::Integer(3), singleton.clone()])
            .expect("real three-call operand-changing invocation");
        let native_pid = native
            .try_spawn_activated_boot_driver(Arc::clone(&activated), native_entry)
            .expect("native fixture process");
        let native_reductions_before = native.vm_registries().runtime_metrics.reductions_total();
        BifTable::test_take_argument_dependent_append_cost_evaluations();
        execution_word_invocation::observation::begin_forward(source, append_offset);
        let mut native_result = None;
        for _ in 0..10000 {
            match native.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                    if owner == native_pid =>
                {
                    native_result = Some(dreamvm_etf::owned_to_etf(value).expect("native result"));
                    break;
                }
                RunResult::Exited(owner, reason, _) if owner == native_pid => {
                    panic!("native dynamic-cost append exited abnormally: {reason:?}");
                }
                RunResult::Exception(owner, error) if owner == native_pid => {
                    panic!("native dynamic-cost append raised: {error:?}");
                }
                _ => {}
            }
        }
        assert_eq!(
            native_result.expect("bounded native append completes"),
            singleton
        );
        let native_reductions =
            native.vm_registries().runtime_metrics.reductions_total() - native_reductions_before;
        assert_eq!(
            BifTable::test_take_argument_dependent_append_cost_evaluations(),
            3,
            "the argument-dependent callback runs for each original CallExt"
        );
        let forwarding = execution_word_invocation::observation::snapshot();
        assert_eq!(forwarding.forward_projections, 3, "{forwarding:?}");
        assert_eq!(forwarding.forward_source_debits, 3, "{forwarding:?}");
        assert_eq!(forwarding.forward_bif_debits, 11, "{forwarding:?}");
        assert_eq!(forwarding.forward_misses, 0, "{forwarding:?}");
        assert_eq!(forwarding.forward_fallbacks, 0, "{forwarding:?}");

        let mut interpreter_bifs = BifTable::new();
        interpreter_bifs.extend_process_bif_resolver();
        interpreter_bifs.test_use_argument_dependent_append_cost();
        let interpreter_environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut interpreter = Scheduler::with_environment(
            dreamvm_atom_table::AtomTable::default(),
            interpreter_bifs,
            interpreter_environment,
        )
        .expect("independent dynamic-cost interpreter");
        let interpreter_module = interpreter
            .activate_portable_module(module)
            .expect("interpreter fixture module");
        let interpreter_call_change = interpreter
            .atom_table()
            .intern("call_change")
            .expect("interpreter wrapper atom");
        let interpreter_entry = interpreter
            .prepare_selected_direct_entry(
                interpreter_call_change,
                &[Term::Integer(3), singleton.clone()],
            )
            .expect("interpreter three-call operand-changing invocation");
        let interpreter_pid = interpreter
            .try_spawn_activated_boot_driver(interpreter_module, interpreter_entry)
            .expect("interpreter fixture process");
        let interpreter_reductions_before = interpreter
            .vm_registries()
            .runtime_metrics
            .reductions_total();
        BifTable::test_take_argument_dependent_append_cost_evaluations();
        let mut interpreter_result = None;
        for _ in 0..10000 {
            match interpreter.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                    if owner == interpreter_pid =>
                {
                    interpreter_result =
                        Some(dreamvm_etf::owned_to_etf(value).expect("interpreter result"));
                    break;
                }
                RunResult::Exited(owner, reason, _) if owner == interpreter_pid => {
                    panic!("interpreter dynamic-cost append exited abnormally: {reason:?}");
                }
                RunResult::Exception(owner, error) if owner == interpreter_pid => {
                    panic!("interpreter dynamic-cost append raised: {error:?}");
                }
                _ => {}
            }
        }
        assert_eq!(
            interpreter_result.expect("bounded interpreter append completes"),
            singleton
        );
        let interpreter_reductions = interpreter
            .vm_registries()
            .runtime_metrics
            .reductions_total()
            - interpreter_reductions_before;
        assert_eq!(
            BifTable::test_take_argument_dependent_append_cost_evaluations(),
            3,
            "the independent interpreter evaluates the same callback per call"
        );
        assert_eq!(native_reductions, interpreter_reductions);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_forwarding_rechecks_published_trace_generation() {
        real_scheduler_forwarding_observer_change(ForwardingObserverChange::SelectedCallCount);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_forwarding_rechecks_actual_debugger_attachment() {
        real_scheduler_forwarding_observer_change(ForwardingObserverChange::DebuggerRegistration);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_forwarding_binding_ends_before_major_gc_and_resume() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("callext_bif_loop", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("the append lifecycle fixture has a raw BEAM source"),
        };
        let head = module
            .functions
            .iter()
            .find(|head| {
                head.arity == 2
                    && module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|name| name.as_str() == "run")
            })
            .expect("real append loop head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("append loop entry offset");
        let arity = head.arity;
        let (start, end) = crate::compiler::function_instruction_range(&module, head);
        let append_offset = (start..end)
            .find(|offset| {
                matches!(&module.instructions[*offset], dreamvm_ir::Instruction::CallExt { dest, .. }
                    if module.atom_image.get(dest.module).unwrap().as_str() == "erlang"
                        && module.atom_image.get(dest.function).unwrap().as_str() == "++"
                        && dest.arity == 2)
            })
            .expect("the exact append CallExt source");
        let (construction, provider) =
            execution_word_invocation::build_selected_integer((*plan).clone());
        let service = provider.upgrade().expect("integer service owner");
        let waiter = pending(service.request_integer_head(
            &module,
            entry_ip,
            arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);

        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("real append scheduler");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("real append module publication");
        let callable = scheduler
            .code_server()
            .admit_current_module(&Atom::known("callext_bif_loop"))
            .expect("actual current append generation");
        assert!(
            provider
                .upgrade()
                .expect("service remains retained")
                .integer_entry_ready(&callable, entry_ip, arity),
            "the original entry is ready before the lifecycle boundary"
        );

        let call_run = scheduler
            .atom_table()
            .intern("call_run")
            .expect("ordinary wrapper atom");
        let singleton = Term::List {
            elements: vec![Term::SmallInteger(0)],
            tail: Box::new(Term::Nil),
        };
        let entry = scheduler
            .prepare_selected_direct_entry(call_run, &[Term::Integer(10_000), singleton.clone()])
            .expect("ordinary append wrapper entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("actual resident append caller");
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
            })
            .expect("the original append process remains resident");
        let vm = Arc::clone(&scheduler.arc_environment().vm_registries);
        execution_word_invocation::observation::begin_forward(source, append_offset);

        let mut yielded = false;
        for _ in 0..100 {
            match scheduler.run_one() {
                RunResult::Yielded(owner) if owner == pid => {
                    let counts = execution_word_invocation::observation::snapshot();
                    if counts.forward_projections > 0 {
                        yielded = true;
                        break;
                    }
                }
                RunResult::Exited(owner, _, _) if owner == pid => {
                    panic!("long append completed before a real native budget yield")
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("long append raised before its first native budget yield: {error:?}")
                }
                _ => {}
            }
        }
        let before_gc = execution_word_invocation::observation::snapshot();
        assert!(
            yielded,
            "the actual append caller reaches a public scheduler yield after forwarding: {before_gc:?}"
        );
        assert!(
            before_gc.forward_projections > 0,
            "the public yield follows an admitted forwarding reader: {before_gc:?}"
        );
        assert_eq!(
            before_gc.forward_source_debits,
            i64::try_from(before_gc.forward_projections).expect("bounded forwarding count"),
            "each forwarding reader retains its original source debit"
        );
        assert_eq!(before_gc.forward_bif_debits, 0, "{before_gc:?}");
        let resumes_at_yield = before_gc.resumes;
        let collections_before = vm.gc_accounting.totals().0;
        dreamvm_gc::reset_gc_observation();
        assert!(scheduler.test_request_major_gc(&pid, &pid, 97641));

        let mut collected = false;
        for _ in 0..1000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, _, _) if owner == pid => {
                    panic!("long append completed before its requested collection")
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("long append raised while its collection was pending: {error:?}")
                }
                _ => {}
            }
            let collections = vm.gc_accounting.totals().0;
            if collections > collections_before {
                collected = true;
                break;
            }
            assert_eq!(
                execution_word_invocation::observation::snapshot().resumes,
                resumes_at_yield,
                "the native continuation does not resume before the requested collection commits"
            );
        }
        assert!(collected, "the original caller's major collection commits");
        let gc_observation = dreamvm_gc::take_gc_observation();
        assert!(
            gc_observation.major_full_sweep_passes > 0,
            "the real major collection completes: {gc_observation:?}"
        );
        let at_collection = execution_word_invocation::observation::snapshot();

        let mut actual = None;
        for _ in 0..10_000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    actual = Some(dreamvm_etf::owned_to_etf(value).expect("append result"));
                    break;
                }
                RunResult::Exited(owner, reason, _) if owner == pid => {
                    panic!("append exited abnormally after collection: {reason:?}")
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("append raised after collection: {error:?}")
                }
                _ => {}
            }
        }
        assert_eq!(
            actual.expect("bounded append completion after collection"),
            singleton,
            "the original selected BIF preserves its value"
        );
        let after_gc = execution_word_invocation::observation::snapshot();
        assert!(
            after_gc.forward_projections > at_collection.forward_projections,
            "a new reader requalifies forwarding after collection: before={at_collection:?}, after={after_gc:?}"
        );
        assert!(
            after_gc.resumes > 0,
            "the suspended native caller resumes: {after_gc:?}"
        );
        assert_eq!(
            after_gc.forward_source_debits,
            i64::try_from(after_gc.forward_projections).expect("bounded forwarding count"),
            "each post-GC host projection carries its original source debit"
        );
        assert_eq!(after_gc.forward_bif_debits, 0, "{after_gc:?}");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_reload_soft_purge() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let reload = lowered_fixture_module("fib", &bifs);
        let purge_module = lowered_fixture_module("purge_live_frame", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                    .expect("parse pinned purge wrapper");
            let module =
                dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower pinned purge wrapper");
            scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate pinned purge wrapper");
        }
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let function = scheduler.atom_table().intern("fib").expect("fib atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Integer(26)])
            .expect("original direct entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original CLI boot-driver entry");
        // This test injects an external observer between native turns.
        // A private ABI budget exit can refill quietly in the same run_one;
        // scheduler tracing requires the actual public stop needed here.
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
            })
            .expect("live native observer target");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..1000 {
            scheduler.run_one();
            if execution_word_invocation::observation::snapshot().exits[1] > 0 {
                break;
            }
        }
        assert!(execution_word_invocation::observation::snapshot().exits[1] > 0);
        let old_identity = scheduler
            .code_server()
            .callable_generation_snapshot(
                &erly_symbols::Atom::known("fib"),
                dreamvm_code_server::ModuleGeneration::Current,
            )
            .expect("original current callable");
        scheduler
            .activate_portable_module(reload)
            .expect("same-source joined reload");
        let old = scheduler
            .code_server()
            .callable_generation_snapshot(
                &erly_symbols::Atom::known("fib"),
                dreamvm_code_server::ModuleGeneration::Old,
            )
            .expect("original callable becomes old");
        assert!(
            old.live_leases > 0,
            "original suspended invocation retains old callable"
        );
        assert_eq!(old.code_server, old_identity.code_server);
        assert_eq!(old.generation, old_identity.generation);
        let purge_owner = scheduler
            .activate_portable_module(purge_module)
            .expect("real purge driver");
        let check = scheduler.atom_table().intern("check").expect("check atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                check,
                &[erly_etf::Term::Atom(erly_symbols::Atom::known("fib"))],
            )
            .expect("real soft purge argument");
        let driver =
            scheduler.spawn_activated_module(Arc::clone(&purge_owner), entry, Default::default());
        let mut refused = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("purge verdict"),
                        erly_etf::Term::Atom(erly_symbols::Atom::known("false"))
                    );
                    refused = true;
                    break;
                }
                RunResult::Exited(owner, _, _) if owner == pid => {
                    panic!("old invocation finished before actual purge scan")
                }
                RunResult::Exception(owner, error) if owner == driver => {
                    panic!("purge driver raised {error:?}")
                }
                _ => {}
            }
        }
        assert!(
            refused,
            "actual soft purge must finish and refuse live native invocation"
        );
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    let actual =
                        dreamvm_etf::owned_to_etf(value).expect("original selected result");
                    let actual = match actual {
                        erly_etf::Term::Integer(value) => i64::from(value),
                        erly_etf::Term::SmallInteger(value) => i64::from(value),
                        other => panic!("unexpected fib value {other:?}"),
                    };
                    assert_eq!(actual, 121393);
                    let counts = execution_word_invocation::observation::snapshot();
                    assert!(
                        counts.resumes > 0,
                        "actual original continuation resumed: {counts:?}"
                    );
                    let check = scheduler.atom_table().intern("check").expect("check atom");
                    let entry = scheduler
                        .prepare_selected_direct_entry(
                            check,
                            &[erly_etf::Term::Atom(erly_symbols::Atom::known("fib"))],
                        )
                        .expect("post-return soft purge argument");
                    let driver =
                        scheduler.spawn_activated_module(purge_owner, entry, Default::default());
                    for _ in 0..5000 {
                        match scheduler.run_one() {
                            RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                                if owner == driver =>
                            {
                                assert_eq!(
                                    dreamvm_etf::owned_to_etf(value)
                                        .expect("post-return purge verdict"),
                                    erly_etf::Term::Atom(erly_symbols::Atom::known("true"))
                                );
                                return;
                            }
                            RunResult::Exception(owner, error) if owner == driver => {
                                panic!("post-return purge raised {error:?}")
                            }
                            _ => {}
                        }
                    }
                    panic!("post-return soft purge did not finish");
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real native fib raised {error:?}")
                }
                _ => {}
            }
        }
        panic!("real native fib did not finish within its bounded scheduler steps")
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_reload_hard_purge() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let reload = lowered_fixture_module("fib", &bifs);
        let purge_module = lowered_fixture_module("purge_live_frame", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                    .expect("parse pinned purge wrapper");
            let module =
                dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower pinned purge wrapper");
            scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate pinned purge wrapper");
        }
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let function = scheduler.atom_table().intern("fib").expect("fib atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Integer(26)])
            .expect("original direct entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original CLI boot-driver entry");
        // This test injects an external observer between native turns.
        // A private ABI budget exit can refill quietly in the same run_one;
        // scheduler tracing requires the actual public stop needed here.
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
            })
            .expect("live native observer target");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..1000 {
            scheduler.run_one();
            if execution_word_invocation::observation::snapshot().exits[1] > 0 {
                break;
            }
        }
        assert!(execution_word_invocation::observation::snapshot().exits[1] > 0);
        let old_identity = scheduler
            .code_server()
            .callable_generation_snapshot(
                &erly_symbols::Atom::known("fib"),
                dreamvm_code_server::ModuleGeneration::Current,
            )
            .expect("original current callable");
        scheduler
            .activate_portable_module(reload)
            .expect("same-source joined reload");
        let old = scheduler
            .code_server()
            .callable_generation_snapshot(
                &erly_symbols::Atom::known("fib"),
                dreamvm_code_server::ModuleGeneration::Old,
            )
            .expect("original callable becomes old");
        assert!(
            old.live_leases > 0,
            "original suspended invocation retains old callable"
        );
        assert_eq!(old.code_server, old_identity.code_server);
        assert_eq!(old.generation, old_identity.generation);
        let purge_owner = scheduler
            .activate_portable_module(purge_module)
            .expect("real purge driver");
        let service = provider.upgrade().expect("original lifecycle owner");
        let continuation_binding = {
            let state = lock(&service.inner.state);
            state
                .bindings
                .iter()
                .find_map(|slot| match slot {
                    BindingSlot::Owned(binding) => Some(Arc::downgrade(binding)),
                    _ => None,
                })
                .expect("actual native continuation binding")
        };
        assert!(
            continuation_binding.upgrade().is_some(),
            "exact original binding is live before purge"
        );
        let purge = scheduler
            .atom_table()
            .intern("do_purge")
            .expect("purge atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                purge,
                &[erly_etf::Term::Atom(erly_symbols::Atom::known("fib"))],
            )
            .expect("real hard purge argument");
        let driver = scheduler.spawn_activated_module(purge_owner, entry, Default::default());
        let mut driver_finished = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, _) if owner == pid => {
                    panic!("old native invocation completed normally before hard purge");
                }
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("hard purge verdict"),
                        erly_etf::Term::Atom(erly_symbols::Atom::known("true"))
                    );
                    driver_finished = true;
                }
                RunResult::Exception(owner, error) if owner == driver => {
                    panic!("hard purge driver raised {error:?}")
                }
                _ => {}
            }
            if driver_finished && !scheduler.test_contains_resident(&pid) {
                assert!(
                    continuation_binding.upgrade().is_some(),
                    "live service still owns exact original binding directory entry"
                );
                service.close();
                drop(service);
                assert!(
                    continuation_binding.upgrade().is_none(),
                    "retired invocation retains no binding after original directory close"
                );
                assert!(
                    scheduler
                        .code_server()
                        .callable_generation_snapshot(
                            &erly_symbols::Atom::known("fib"),
                            dreamvm_code_server::ModuleGeneration::Old
                        )
                        .is_none()
                );
                return;
            }
        }
        panic!(
            "actual hard purge did not retire original native invocation within bounded scheduler steps"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_trace_interrupt() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let readback_module = lowered_fixture_module("apply_intercept_dispatch_test", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                    .expect("parse pinned purge wrapper");
            let module =
                dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower pinned purge wrapper");
            scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate pinned purge wrapper");
        }
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let function = scheduler.atom_table().intern("fib").expect("fib atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Integer(26)])
            .expect("original direct entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original CLI boot-driver entry");
        // This test injects an external observer between native turns.
        // A private ABI budget exit can refill quietly in the same run_one;
        // scheduler tracing requires the actual public stop needed here.
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
            })
            .expect("live native observer target");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..1000 {
            scheduler.run_one();
            if execution_word_invocation::observation::snapshot().exits[1] > 0 {
                break;
            }
        }
        assert!(execution_word_invocation::observation::snapshot().exits[1] > 0);
        let environment = scheduler.arc_environment();
        let epoch_before = environment.code_load_epoch.load();
        let erlang = scheduler
            .code_server()
            .acquire_current_for_dispatch(&erly_symbols::Atom::known("erlang"))
            .expect("actual pinned erlang wrapper owner");
        let mfa = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("fib")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("fib")),
            erly_etf::Term::SmallInteger(1),
        ]);
        let pattern = scheduler
            .atom_table()
            .intern("trace_pattern")
            .expect("trace_pattern atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                pattern,
                &[
                    mfa.clone(),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
                    erly_etf::Term::List {
                        elements: vec![erly_etf::Term::Atom(erly_symbols::Atom::known(
                            "call_count",
                        ))],
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                ],
            )
            .expect("actual trace pattern argument cohort");
        let driver =
            scheduler.spawn_activated_module(Arc::clone(&erlang), entry, Default::default());
        let mut installed = false;
        let mut finished = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                    let value = dreamvm_etf::owned_to_etf(value).expect("trace publication result");
                    assert!(matches!(
                        value,
                        erly_etf::Term::SmallInteger(1) | erly_etf::Term::Integer(1)
                    ));
                    assert!(
                        environment.code_load_epoch.load() > epoch_before,
                        "actual trace publication advances original shared epoch"
                    );
                    installed = true;
                }
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    assert!(
                        installed,
                        "original native process must survive to actual trace publication"
                    );
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("original resumed result"),
                        erly_etf::Term::Integer(121393)
                    );
                    finished = true;
                }
                RunResult::Exception(owner, error) if owner == driver || owner == pid => {
                    panic!("real trace interrupt law raised {error:?}")
                }
                _ => {}
            }
            if installed && finished {
                break;
            }
        }
        assert!(
            installed && finished,
            "real publication and original fib must finish within bounded slots"
        );
        let counts = execution_word_invocation::observation::snapshot();
        assert!(
            counts.exits[2] > 0,
            "actual generated Interrupt2 after trace barrier: {counts:?}"
        );
        assert!(
            counts.resumes > 0,
            "original yielded native control resumed: {counts:?}"
        );
        // The pinned trace_info export is a NIF stub. The committed generic
        // apply driver reaches the real process-BIF interception instead.
        let readback_owner = scheduler
            .activate_portable_module(readback_module)
            .expect("original real apply driver publication");
        let info = scheduler
            .atom_table()
            .intern("dynamic_apply")
            .expect("generic apply atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                info,
                &[
                    erly_etf::Term::Atom(erly_symbols::Atom::known("erlang")),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("trace_info")),
                    erly_etf::Term::List {
                        elements: vec![
                            mfa,
                            erly_etf::Term::Atom(erly_symbols::Atom::known("call_count")),
                        ],
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                ],
            )
            .expect("actual trace readback apply cohort");
        let driver = scheduler.spawn_activated_module(readback_owner, entry, Default::default());
        for _ in 0..5000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                    let erly_etf::Term::Tuple(ref values) =
                        dreamvm_etf::owned_to_etf(value).expect("actual trace readback")
                    else {
                        panic!("call count must return tuple");
                    };
                    assert_eq!(
                        values.first(),
                        Some(&erly_etf::Term::Atom(erly_symbols::Atom::known(
                            "call_count"
                        )))
                    );
                    assert!(
                        matches!(values.get(1), Some(erly_etf::Term::SmallInteger(n)) if *n > 0)
                            || matches!(values.get(1), Some(erly_etf::Term::Integer(n)) if *n > 0),
                        "ordinary bytecode must publish actual positive call count: {values:?}"
                    );
                    return;
                }
                RunResult::Exception(owner, error) if owner == driver => {
                    panic!("trace readback raised {error:?}")
                }
                _ => {}
            }
        }
        panic!("actual trace readback did not finish within bounded slots");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_remote_trace_route_interrupt() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let tracer_module = lowered_fixture_module("selected_call_trace", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        {
            let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                .expect("parse pinned tracing wrapper");
            let module =
                dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower pinned tracing wrapper");
            scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate pinned tracing wrapper");
        }
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let tracer_owner = scheduler
            .activate_portable_module(tracer_module)
            .expect("real mailbox tracer publication");
        let tracer_entry = scheduler
            .atom_table()
            .intern("barrier_mailbox")
            .expect("mailbox tracer atom");
        let tracer = scheduler.spawn_activated_module(
            tracer_owner,
            scheduler
                .prepare_selected_direct_entry(tracer_entry, &[])
                .expect("real mailbox tracer entry"),
            Default::default(),
        );
        let fib = scheduler.atom_table().intern("fib").expect("fib atom");
        let entry = scheduler
            .prepare_selected_direct_entry(fib, &[erly_etf::Term::Integer(28)])
            .expect("original direct entry");
        let target = scheduler
            .try_spawn_activated_boot_driver(activated, entry)
            .expect("original CLI boot-driver entry");
        // This test injects an external observer between native turns.
        // A private ABI budget exit can refill quietly in the same run_one;
        // scheduler tracing requires the actual public stop needed here.
        scheduler
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
            })
            .expect("live native observer target");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..1000 {
            scheduler.run_one();
            if execution_word_invocation::observation::snapshot().exits[1] > 0 {
                break;
            }
        }
        let initial = execution_word_invocation::observation::snapshot();
        assert!(initial.exits[1] > 0, "native fib body entered: {initial:?}");
        assert_eq!(initial.exits[2], 0, "target has not been interrupted yet");

        let env = scheduler.arc_environment();
        let epoch_before_route = env.code_load_epoch.load();
        let erlang = scheduler
            .code_server()
            .acquire_current_for_dispatch(&erly_symbols::Atom::known("erlang"))
            .expect("actual pinned erlang wrapper owner");
        let trace = scheduler.atom_table().intern("trace").expect("trace atom");
        let options = erly_etf::Term::List {
            elements: vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("call")),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("tracer")),
                    erly_etf::Term::Pid(tracer.to_erly()),
                ]),
            ],
            tail: Box::new(erly_etf::Term::Nil),
        };
        let entry = scheduler
            .prepare_selected_direct_entry(
                trace,
                &[
                    erly_etf::Term::Pid(target.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
                    options,
                ],
            )
            .expect("actual remote trace route argument cohort");
        let driver =
            scheduler.spawn_activated_module(Arc::clone(&erlang), entry, Default::default());
        let mut route_enabled = false;
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == driver => {
                    assert!(matches!(
                        dreamvm_etf::owned_to_etf(value).expect("trace route result"),
                        erly_etf::Term::SmallInteger(1) | erly_etf::Term::Integer(1)
                    ));
                    route_enabled = true;
                }
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == target => {
                    panic!("native fib finished before its route barrier: {value:?}")
                }
                RunResult::Exception(owner, error) if owner == driver || owner == target => {
                    panic!("remote trace route failed: {error:?}")
                }
                _ => {}
            }
            if route_enabled {
                break;
            }
        }
        assert!(
            route_enabled,
            "remote trace route commits within bounded slots"
        );
        let epoch_after_route = env.code_load_epoch.load();
        assert!(
            epoch_after_route > epoch_before_route,
            "completed live tracee-row publication advances the original epoch"
        );
        for _ in 0..1000 {
            if execution_word_invocation::observation::snapshot().exits[2] > 0 {
                break;
            }
            scheduler.run_one();
        }
        let interrupted = execution_word_invocation::observation::snapshot();
        assert!(
            interrupted.exits[2] > 0,
            "the live route publication interrupts generated fib: {interrupted:?}"
        );
        assert!(
            scheduler.test_contains_resident(&target),
            "the interrupted original process continues from its paid source"
        );

        let mut target_result = None;
        for _ in 0..20000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == target => {
                    target_result = Some(dreamvm_etf::owned_to_etf(value).expect("fib result"));
                }
                RunResult::Exception(owner, error) if owner == target => {
                    panic!("remote trace continuation failed: {error:?}")
                }
                _ => {}
            }
            if target_result.is_some() {
                break;
            }
        }
        assert_eq!(
            target_result,
            Some(erly_etf::Term::Integer(317811)),
            "the original fib computation resumes to its expected result"
        );
        assert!(
            execution_word_invocation::observation::snapshot().resumes > 0,
            "the original generated invocation resumes through its canonical source"
        );
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn cold_integer_observations_are_exact_weak_and_budgeted() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let mut first = real_binding_harness(&plan);
        let service = first.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut first, Arc::clone(&module));
        let callable = first
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let entry = module
            .resolve_function(&erly_symbols::Atom::known("fib"), 1)
            .expect("fib entry");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&callable, entry, 1));
        }
        assert!(service.observe_cold_integer_entry(&callable, entry, 1));
        assert_eq!(
            first
                .server
                .callable_generation_snapshot(
                    module.module_name(),
                    dreamvm_code_server::ModuleGeneration::Current
                )
                .unwrap()
                .live_leases,
            1
        );
        publish_real_binding_module(&mut first, Arc::clone(&module));
        let replacement = first
            .server
            .admit_current_module(module.module_name())
            .expect("replacement callable");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&replacement, entry, 1));
        }
        assert!(service.observe_cold_integer_entry(&replacement, entry, 1));
        assert_eq!(
            lock(&service.inner.state)
                .cold_entries
                .iter()
                .flatten()
                .count(),
            2
        );
        assert!(!service.observe_cold_integer_entry(&replacement, entry + 1, 1));
        assert!(!service.observe_cold_integer_entry(&replacement, entry - 1, 1));
        {
            let state = lock(&service.inner.state);
            let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
                unreachable!("the real fixture has an exact source");
            };
            assert_eq!(
                cold_entry_range(&state.cold_entries, source, entry, 1).len(),
                2
            );
            let keys: Vec<_> = state
                .cold_entries
                .iter()
                .flatten()
                .map(|row| (row.source, row.entry_ip, row.arity))
                .collect();
            assert!(keys.windows(2).all(|pair| pair[0] <= pair[1]));
            assert_eq!(keys.len(), 4);
        }
        drop(callable);
        drop(replacement);
        drop(first.server);
        let mut foreign = real_binding_harness(&plan);
        publish_real_binding_module(&mut foreign, module);
        let fresh = foreign
            .server
            .admit_current_module(&erly_symbols::Atom::known("fib"))
            .expect("fresh exact callable");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&fresh, entry, 1));
        }
        assert!(service.observe_cold_integer_entry(&fresh, entry, 1));
        assert_eq!(
            lock(&service.inner.state)
                .cold_entries
                .iter()
                .flatten()
                .count(),
            1,
            "expired passive identities are pruned"
        );
        let before = service.snapshot();
        assert!(before.physical.cold_directory_bytes_created > 0);
        service.close();
        let after = service.snapshot();
        assert_eq!(after.reservation, VmNativeTextReservation::empty());
        assert_eq!(
            after.physical.cold_directory_bytes_created,
            after.physical.cold_directory_bytes_released
        );
    }

    #[cfg(all(
        feature = "execution-word-jit",
        feature = "scoped-term-control-jit",
        target_arch = "x86_64",
        target_os = "linux",
        not(miri)
    ))]
    #[test]
    fn cold_term_full_misses_advance_bounded_sweep_and_reclaim_expired_rows() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let product = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;

        let mut old = real_binding_harness(&plan);
        let service = old.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut old, Arc::clone(&module));
        let old_generation = old
            .server
            .admit_current_module(module.module_name())
            .expect("original callable generation");

        let mut live = real_binding_harness(&plan);
        publish_real_binding_module(&mut live, Arc::clone(&module));
        let live_generation = live
            .server
            .admit_current_module(module.module_name())
            .expect("independent live callable generation");
        let source = match live_generation.module().module().metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => panic!("committed fixture has raw source identity"),
        };

        let capacity = {
            let mut state = lock(&service.inner.state);
            let capacity = state.cold_entries.len();
            assert!(capacity > COLD_ENTRY_RECLAIM_BATCH * 2);
            for (entry_ip, slot) in state.cold_entries.iter_mut().enumerate() {
                *slot = Some(ColdEntryObservation {
                    product,
                    generation: if entry_ip == 0 {
                        old_generation.observe()
                    } else {
                        live_generation.observe()
                    },
                    source,
                    entry_ip,
                    arity: 1,
                    count: 1,
                    policy: ColdEntryPolicy::Observing,
                });
            }
            state.cold_prune_cursor = 0;
            capacity
        };

        for _ in 0..2 {
            assert!(!service.observe_cold_product_entry(&live_generation, capacity, 1, product,));
        }
        assert_eq!(
            lock(&service.inner.state).cold_prune_cursor,
            COLD_ENTRY_RECLAIM_BATCH * 2
        );

        drop(old_generation);
        drop(old.server);
        let mut reclaimed = false;
        for _ in 0..=capacity.div_ceil(COLD_ENTRY_RECLAIM_BATCH) + 2 {
            assert!(!service.observe_cold_product_entry(&live_generation, capacity, 1, product,));
            let state = lock(&service.inner.state);
            if !state
                .cold_entries
                .iter()
                .flatten()
                .any(|row| row.entry_ip == 0)
            {
                reclaimed = true;
                break;
            }
        }
        assert!(reclaimed, "the cursor eventually reaches the expired row");
        {
            let state = lock(&service.inner.state);
            let rows: Vec<_> = state.cold_entries.iter().flatten().collect();
            assert_eq!(rows.len(), capacity);
            assert_eq!(rows.first().map(|row| row.entry_ip), Some(1));
            assert_eq!(rows.last().map(|row| row.entry_ip), Some(capacity));
            assert!(
                rows.iter()
                    .all(|row| row.generation.matches(&live_generation))
            );
            assert!(
                rows.windows(2)
                    .all(|pair| pair[0].entry_ip < pair[1].entry_ip)
            );
        }
        service.close();
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn cold_integer_retries_threshold_after_full_directory_miss() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().unwrap();
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .unwrap();
        let entry = module.resolve_function(&Atom::known("fib"), 1).unwrap();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            unreachable!()
        };
        {
            let mut state = lock(&service.inner.state);
            for (offset, slot) in state.cold_entries.iter_mut().enumerate() {
                *slot = Some(ColdEntryObservation {
                    #[cfg(any(
                        feature = "scoped-term-control-jit",
                        feature = "scoped-transaction-jit"
                    ))]
                    product:
                        crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
                    generation: callable.observe(),
                    source,
                    entry_ip: entry + offset + 1,
                    arity: 1,
                    count: INTEGER_COLD_OBSERVATIONS,
                    policy: ColdEntryPolicy::UnsupportedHead,
                });
            }
        }
        for _ in 0..INTEGER_COLD_OBSERVATIONS {
            assert!(!service.observe_cold_integer_entry(&callable, entry, 1));
        }
        lock(&service.inner.state)
            .cold_entries
            .last_mut()
            .unwrap()
            .take();
        assert!(
            service.observe_cold_integer_entry(&callable, entry, 1),
            "the atomic threshold survives temporary directory refusal"
        );
        service.close();
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn cold_integer_owned_observations_do_not_starve_another_generation() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().unwrap();
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let original = harness
            .server
            .admit_current_module(module.module_name())
            .unwrap();
        let entry = module.resolve_function(&Atom::known("fib"), 1).unwrap();
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let fresh = harness
            .server
            .admit_current_module(module.module_name())
            .unwrap();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            unreachable!()
        };
        {
            let mut state = lock(&service.inner.state);
            for (offset, slot) in state.cold_entries.iter_mut().enumerate() {
                *slot = Some(ColdEntryObservation {
                    #[cfg(any(
                        feature = "scoped-term-control-jit",
                        feature = "scoped-transaction-jit"
                    ))]
                    product:
                        crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
                    generation: original.observe(),
                    source,
                    entry_ip: entry + offset,
                    arity: 1,
                    count: INTEGER_COLD_OBSERVATIONS,
                    policy: ColdEntryPolicy::InterpreterOnly,
                });
            }
        }
        for _ in 1..INTEGER_COLD_OBSERVATIONS {
            assert!(!service.observe_cold_integer_entry(&fresh, entry, 1));
        }
        assert!(
            service.observe_cold_integer_entry(&fresh, entry, 1),
            "owned artifact state replaces redundant observation metadata"
        );
        assert!(service.integer_entry_ready(&original, entry, 1));
        service.close();
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn integer_owned_request_race_preserves_ready_nomination() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().unwrap();
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .unwrap();
        let entry = module.resolve_function(&Atom::known("fib"), 1).unwrap();
        for _ in 1..INTEGER_COLD_OBSERVATIONS {
            assert!(matches!(
                service.probe_integer_entry(&callable, entry, 1),
                IntegerEntryProbe::Declined
            ));
        }
        assert!(matches!(
            service.probe_integer_entry(&callable, entry, 1),
            IntegerEntryProbe::Request
        ));
        let pending =
            service.request_integer_head(&module, entry, 1, &bifs, declaration(plan.limits()));
        service.observe_cold_integer_head_result(&callable, entry, 1, &pending);
        let waiter = self::pending(pending);
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        // The worker can complete between the original probe and its request.
        let owned =
            service.request_integer_head(&module, entry, 1, &bifs, declaration(plan.limits()));
        assert!(matches!(owned, NativeTextRequest::Owned));
        service.observe_cold_integer_head_result(&callable, entry, 1, &owned);
        for _ in 0..3 {
            assert!(
                matches!(
                    service.probe_integer_entry(&callable, entry, 1),
                    IntegerEntryProbe::Ready
                ),
                "successful ownership must not become a final negative nomination"
            );
        }
        service.close();
    }

    /// Only a refusal that nothing later changes may stop the interpreter from
    /// asking: a head still being observed keeps asking, a source with no
    /// definitions is final for its exact generation, and a replacement
    /// generation starts over.
    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn integer_probe_reports_only_settled_refusals_as_final() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("jit_ytuple", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let first = module
            .resolve_function(&erly_symbols::Atom::known("firstsum"), 1)
            .expect("first real head");
        let other = module
            .resolve_function(&erly_symbols::Atom::known("pairbuild"), 1)
            .expect("other real head");
        for _ in 0..7 {
            assert!(matches!(
                service.probe_integer_entry(&callable, first, 1),
                IntegerEntryProbe::Declined
            ));
        }
        assert!(matches!(
            service.probe_integer_entry(&callable, first, 1),
            IntegerEntryProbe::Request
        ));
        let request = service.request_module(&module, &bifs, declaration(plan.limits()));
        service.observe_cold_request_result(&callable, first, 1, &request);
        assert!(matches!(
            service.probe_integer_entry(&callable, other, 1),
            IntegerEntryProbe::DeclinedForGeneration
        ));
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let fresh = harness
            .server
            .admit_current_module(module.module_name())
            .expect("fresh exact generation");
        assert!(matches!(
            service.probe_integer_entry(&fresh, other, 1),
            IntegerEntryProbe::Declined
        ));
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn cold_no_definitions_reuses_exact_generation_across_heads() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("jit_ytuple", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let first = module
            .resolve_function(&erly_symbols::Atom::known("firstsum"), 1)
            .expect("first real head");
        let other = module
            .resolve_function(&erly_symbols::Atom::known("pairbuild"), 1)
            .expect("other real head");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&callable, first, 1));
        }
        assert!(service.observe_cold_integer_entry(&callable, first, 1));
        let request = service.request_module(&module, &bifs, declaration(plan.limits()));
        assert!(matches!(
            request,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        service.observe_cold_request_result(&callable, first, 1, &request);
        for _ in 0..16 {
            assert!(!service.observe_cold_integer_entry(&callable, other, 1));
        }
        service.observe_cold_request_result(
            &callable,
            first,
            1,
            &NativeTextRequest::Bypass(NativeTextTerminal::WorkerUnavailable),
        );
        assert!(!service.observe_cold_integer_entry(&callable, other, 1));
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let fresh = harness
            .server
            .admit_current_module(module.module_name())
            .expect("fresh exact generation");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&fresh, other, 1));
        }
        assert!(service.observe_cold_integer_entry(&fresh, other, 1));
        service.observe_cold_request_result(
            &fresh,
            other,
            1,
            &NativeTextRequest::Bypass(NativeTextTerminal::BackendRejected),
        );
        assert!(service.observe_cold_integer_entry(&fresh, other, 1));
    }

    #[cfg(all(feature = "execution-word-jit", feature = "scoped-term-control-jit",))]
    #[test]
    fn cold_term_refusals_preserve_exact_head_readiness() {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("map_ops_test", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let unsupported = module
            .resolve_function(&erly_symbols::Atom::known("term_control_replay"), 2)
            .expect("unsupported term-control head");
        let supported = module
            .resolve_function(&erly_symbols::Atom::known("term_control"), 2)
            .expect("supported term-control head");
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => panic!("committed fixture has raw source identity"),
        };
        let product = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;

        assert!(
            !callable
                .module()
                .native_nomination_is_refused(unsupported, 2, product)
        );
        for _ in 0..7 {
            assert!(!service.observe_cold_product_entry(&callable, unsupported, 2, product,));
        }
        assert!(
            !callable
                .module()
                .native_nomination_is_refused(unsupported, 2, product)
        );
        assert!(service.observe_cold_product_entry(&callable, unsupported, 2, product,));
        let request =
            service.request_term_head(&module, unsupported, 2, &bifs, declaration(plan.limits()));
        assert!(matches!(
            &request,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        service.observe_cold_product_result(&callable, unsupported, 2, &request, product);
        assert!(
            callable
                .module()
                .native_nomination_is_refused(unsupported, 2, product)
        );
        assert!(
            !callable
                .module()
                .native_nomination_is_refused(supported, 2, product)
        );
        assert!(
            !callable
                .module()
                .native_nomination_is_refused(unsupported, 1, product)
        );
        assert!(!callable.module().native_nomination_is_refused(
            unsupported,
            2,
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT,
        ));

        for _ in 0..7 {
            assert!(!service.observe_cold_product_entry(&callable, supported, 2, product,));
        }
        assert_eq!(lock(&service.inner.state).occupied_term_entries, 0);
        reset_term_control_head_directory_lookups();
        for _ in 0..8 {
            assert!(!service.selected_term_control_entry_ready(&callable, supported, 2));
        }
        assert_eq!(
            term_control_head_directory_lookups(),
            0,
            "the empty authoritative term directory is a complete negative"
        );
        assert!(service.observe_cold_product_entry(&callable, supported, 2, product,));
        {
            let state = lock(&service.inner.state);
            assert_eq!(state.cold_entries.iter().flatten().count(), 2);
            assert!(state.cold_entries.iter().flatten().any(|row| {
                row.source == source
                    && row.entry_ip == unsupported
                    && row.arity == 2
                    && row.product() == product
                    && row.generation.matches(&callable)
                    && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
            }));
            assert!(state.cold_entries.iter().flatten().any(|row| {
                row.entry_ip == supported
                    && row.arity == 2
                    && row.product() == product
                    && row.generation.matches(&callable)
                    && row.count == INTEGER_COLD_OBSERVATIONS
            }));
        }

        let request =
            service.request_term_head(&module, supported, 2, &bifs, declaration(plan.limits()));
        service.observe_cold_product_result(&callable, supported, 2, &request, product);
        assert!(
            !callable
                .module()
                .native_nomination_is_refused(supported, 2, product)
        );
        let waiter = pending(request);
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        service.observe_cold_product_result(
            &callable,
            supported,
            2,
            &NativeTextRequest::Owned,
            product,
        );
        assert!(
            !callable
                .module()
                .native_nomination_is_refused(supported, 2, product),
            "successful Owned settlement cannot become a negative source fact"
        );
        reset_term_control_head_directory_lookups();
        assert!(!service.selected_term_control_entry_ready(&callable, unsupported, 2));
        assert!(service.selected_term_control_entry_ready(&callable, supported, 2));
        assert_eq!(
            term_control_head_directory_lookups(),
            1,
            "the exact refusal skips discovery while the published sibling remains ready"
        );
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let fresh = harness
            .server
            .admit_current_module(module.module_name())
            .expect("replacement has its own runtime stream");
        assert!(
            !fresh
                .module()
                .native_nomination_is_refused(unsupported, 2, product)
        );
        assert!(
            callable
                .module()
                .native_nomination_is_refused(unsupported, 2, product)
        );
        drop(fresh);
        drop(callable);
        drop(harness.server);
        service.close();
        await_closed(&service);
    }

    #[cfg(all(feature = "execution-word-jit", feature = "scoped-term-control-jit"))]
    #[test]
    fn cached_term_control_refusals_skip_head_directory_discovery() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("subsys_counters", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let entry_ip = module
            .resolve_function(&erly_symbols::Atom::known("run"), 2)
            .expect("real fixture runner head");
        let product = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;
        let request =
            service.request_term_head(&module, entry_ip, 2, &bifs, declaration(plan.limits()));
        assert!(matches!(
            &request,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        for _ in 0..7 {
            assert!(!service.observe_cold_product_entry(&callable, entry_ip, 2, product));
        }
        assert!(service.observe_cold_product_entry(&callable, entry_ip, 2, product));
        service.observe_cold_product_result(&callable, entry_ip, 2, &request, product);

        reset_term_control_head_directory_lookups();
        for _ in 0..8 {
            assert!(!service.selected_term_control_entry_ready(&callable, entry_ip, 2));
            assert!(!service.observe_cold_product_entry(&callable, entry_ip, 2, product));
        }
        assert_eq!(
            term_control_head_directory_lookups(),
            0,
            "an exact ABI 3.0 refusal avoids repeated head-directory scans"
        );

        drop(callable);
        drop(harness.server);
        service.close();
        await_closed(&service);
    }

    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit"
    ))]
    #[test]
    fn cold_unsupported_heads_stop_preparation_but_transient_refusals_retry() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("rec_mutual", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let entry = module
            .resolve_function(&erly_symbols::Atom::known("traced_hev"), 2)
            .expect("unsupported tracing wrapper entry");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&callable, entry, 2));
        }
        assert!(service.observe_cold_integer_entry(&callable, entry, 2));
        // This real module has a nominated scalar loop; its tracing wrapper
        // remains interpreted. A short leaf-only module now correctly has no
        // nominated integer definitions and cannot prove this distinction.
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        assert!(
            module.functions.iter().any(|head| {
                module
                    .label_offsets
                    .get(&head.entry)
                    .is_some_and(|ip| service.integer_entry_ready(&callable, *ip, head.arity))
            }),
            "the owned artifact serves a real nominated recursive head"
        );
        assert!(!service.integer_entry_ready(&callable, entry, 2));
        let request = service.request_module(&module, &bifs, declaration(plan.limits()));
        assert!(matches!(request, NativeTextRequest::Owned));
        service.observe_cold_request_result(&callable, entry, 2, &request);
        for _ in 0..16 {
            assert!(!service.observe_cold_integer_entry(&callable, entry, 2));
        }
        let transient = NativeTextRequest::Bypass(NativeTextTerminal::WorkerUnavailable);
        service.observe_cold_request_result(&callable, entry, 2, &transient);
        assert!(
            !service.observe_cold_integer_entry(&callable, entry, 2),
            "a delayed transient result cannot erase definite unsupported observation"
        );
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let replacement = harness
            .server
            .admit_current_module(module.module_name())
            .expect("fresh exact generation");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&replacement, entry, 2));
        }
        assert!(service.observe_cold_integer_entry(&replacement, entry, 2));
        // Unit-level typed transient outcome, independent of actual allocation pressure.
        let transient = NativeTextRequest::Bypass(NativeTextTerminal::WorkerUnavailable);
        service.observe_cold_request_result(&replacement, entry, 2, &transient);
        assert!(service.observe_cold_integer_entry(&replacement, entry, 2));
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_native_major_gc_preserves_ordinary_ancestor_roots() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let caller = lowered_fixture_module("fun_call_test", &bifs);
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            _ => panic!("real fixture source"),
        };
        let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
        let service = provider
            .upgrade()
            .expect("original construction retains service");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        drop(service);
        let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ));
        let mut scheduler = Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("qualified real scheduler");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let caller = scheduler
            .activate_portable_module(caller)
            .expect("real ancestor wrapper");
        let function = scheduler
            .atom_table()
            .intern("apply_sequence")
            .expect("apply sequence atom");
        let entry = scheduler
            .prepare_selected_direct_entry(
                function,
                &[
                    erly_etf::Term::Export(erly_etf::Export {
                        module: erly_symbols::Atom::known("fib"),
                        function: erly_symbols::Atom::known("fib"),
                        arity: 1,
                    }),
                    erly_etf::Term::List {
                        elements: vec![erly_etf::Term::Integer(26)],
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                    erly_etf::Term::SmallInteger(2),
                ],
            )
            .expect("original heap-backed ancestor argument cohort");
        let pid = scheduler
            .try_spawn_activated_boot_driver(caller, entry)
            .expect("original boot-driver entry");
        // The joined fib owner remains in the original dispatch registry.
        drop(activated);
        // This test injects an external observer between native turns.
        // A private ABI budget exit can refill quietly in the same run_one;
        // scheduler tracing requires the actual public stop needed here.
        scheduler
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SCHED;
            })
            .expect("live native observer target");
        execution_word_invocation::observation::begin(source, 256);
        for _ in 0..1000 {
            match scheduler.run_one() {
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("real ancestor wrapper raised before native yield: {error:?}");
                }
                RunResult::Exited(owner, reason, value) if owner == pid => {
                    panic!(
                        "real ancestor wrapper exited before native yield: {reason:?}, {:?}, counts {:?}",
                        dreamvm_etf::owned_to_etf(value),
                        execution_word_invocation::observation::snapshot()
                    );
                }
                RunResult::NodeTerminated(reason) => {
                    panic!("node terminated before ancestor native yield: {reason:?}")
                }
                _ => {}
            }
            if execution_word_invocation::observation::snapshot().exits[1] > 0 {
                break;
            }
        }
        let before = execution_word_invocation::observation::snapshot();
        assert!(before.exits[1] > 0, "actual native control is suspended");
        let collections = scheduler.vm_registries().gc_accounting.totals().0;
        assert!(
            scheduler.test_request_major_gc(&pid, &pid, 97002),
            "original selected major-GC request"
        );
        let mut collected = false;
        for _ in 0..1000 {
            scheduler.run_one();
            let after = execution_word_invocation::observation::snapshot();
            assert_eq!(
                after.resumes, before.resumes,
                "requested collection precedes the first post-request native resume"
            );
            if scheduler.vm_registries().gc_accounting.totals().0 > collections {
                collected = true;
                break;
            }
        }
        assert!(
            collected,
            "original running root inventory completes requested collection"
        );
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).expect("original ancestor result"),
                        erly_etf::Term::List {
                            elements: vec![
                                erly_etf::Term::Integer(121393),
                                erly_etf::Term::Integer(121393)
                            ],
                            tail: Box::new(erly_etf::Term::Nil),
                        }
                    );
                    assert!(
                        execution_word_invocation::observation::snapshot().resumes > before.resumes,
                        "actual native control resumes after collection"
                    );
                    return;
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("ancestor root GC law raised {error:?}")
                }
                _ => {}
            }
        }
        panic!("collected native ancestor did not finish within bounded slots");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn purged_generations_release_their_binding_slots_instead_of_exhausting_the_directory() {
        use dreamvm_code_server::{
            CodePermissionAdmission, CodePermissionPurpose, PrepareCallablePurge,
        };
        let bifs = Arc::new(BifTable::new());
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let name = module.module_name().clone();
        let mut harness = real_binding_harness(&plan);
        let service = harness
            .provider
            .upgrade()
            .expect("sole owner keeps provider live");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        let capacity = plan.limits().capacity().max_entries().get();
        for reload in 0..capacity + 8 {
            publish_real_binding_module(&mut harness, Arc::clone(&module));
            let CodePermissionAdmission::Acquired(permission) = harness
                .server
                .try_code_permission(CodePermissionPurpose::Mutation)
            else {
                panic!("isolated purge")
            };
            match harness
                .server
                .prepare_old_callable_purge(&permission, &name)
                .expect("exact purge permission")
            {
                PrepareCallablePurge::Prepared(token) => harness
                    .server
                    .complete_old_callable_purge(&permission, &mut Some(token))
                    .expect("exact purge completes"),
                PrepareCallablePurge::NoOldGeneration => {}
                other => panic!("an idle old generation purges directly: {other:?}"),
            }
            permission.release().expect("release purge authority");
            let callable = harness
                .server
                .admit_current_module(&name)
                .expect("ordinary callable activation");
            service
                .bind_callable(&mut harness.server, &callable)
                .unwrap_or_else(|error| panic!("reload {reload} of {capacity} binds: {error:?}"));
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn real_fib_service_bindings_reuse_exact_generations_and_retire_after_last_activation() {
        use dreamvm_code_server::{ModuleGeneration, NativeGenerationBindingRejection};
        let bifs = Arc::new(BifTable::new());
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let name = module.module_name().clone();
        let mut harness = real_binding_harness(&plan);
        let service = harness
            .provider
            .upgrade()
            .expect("sole owner keeps provider live");
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let first_callable = harness
            .server
            .admit_current_module(&name)
            .expect("ordinary callable activation");
        let first = service
            .bind_callable(&mut harness.server, &first_callable)
            .expect("same service generation binding");
        let repeat = service
            .bind_callable(&mut harness.server, &first_callable)
            .expect("exact generation reuses binding");
        assert!(Arc::ptr_eq(&first.binding, &repeat.binding));
        assert_eq!(
            harness
                .server
                .callable_generation_snapshot(&name, ModuleGeneration::Current)
                .unwrap()
                .live_leases,
            1
        );
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let second_callable = harness
            .server
            .admit_current_module(&name)
            .expect("reloaded ordinary activation");
        let second = service
            .bind_callable(&mut harness.server, &second_callable)
            .expect("same-source reload gets exact binding");
        assert!(!Arc::ptr_eq(&first.binding, &second.binding));
        assert!(Arc::ptr_eq(
            first.binding.artifact.as_ref().unwrap(),
            second.binding.artifact.as_ref().unwrap()
        ));
        assert!(!Arc::ptr_eq(
            first.binding.generation.as_ref().unwrap(),
            second.binding.generation.as_ref().unwrap()
        ));
        assert!(first.matches_activation(&first_callable));
        assert!(!first.matches_activation(&second_callable));
        assert!(second.matches_activation(&second_callable));
        {
            // Both generations use the same artifact and original source.
            // Its helper table can only be borrowed by its own callable.
            assert!(
                first
                    .scalar_binary_sites_for_callable(&first_callable)
                    .is_some()
            );
            assert!(
                first
                    .scalar_binary_sites_for_callable(&second_callable)
                    .is_none()
            );
            assert!(
                second
                    .scalar_binary_sites_for_callable(&second_callable)
                    .is_some()
            );
            assert!(
                second
                    .scalar_binary_sites_for_callable(&first_callable)
                    .is_none()
            );
        }
        drop(first_callable);
        drop(second_callable);
        assert_eq!(
            harness
                .server
                .callable_generation_snapshot(&name, ModuleGeneration::Old)
                .unwrap()
                .live_leases,
            0
        );
        assert_eq!(
            harness
                .server
                .callable_generation_snapshot(&name, ModuleGeneration::Current)
                .unwrap()
                .live_leases,
            0
        );
        let mut foreign = real_binding_harness(&plan);
        publish_real_binding_module(&mut foreign, Arc::clone(&module));
        let foreign_callable = foreign
            .server
            .admit_current_module(&name)
            .expect("foreign ordinary activation");
        let before = service.snapshot();
        assert!(matches!(
            service.bind_callable(&mut foreign.server, &foreign_callable),
            Err(SelectedBindingError::Generation(
                NativeGenerationBindingRejection::ForeignService
            ))
        ));
        let after = service.snapshot();
        assert_eq!(after.reservation, before.reservation);
        assert_eq!(after.owned_entries, before.owned_entries);
        assert_eq!(after.live_outcomes, before.live_outcomes);
        assert_eq!(after.product_accounting, before.product_accounting);
        let activation = (
            second,
            harness
                .server
                .admit_current_module(&name)
                .expect("actual activation retained"),
        );
        assert!(activation.0.matches_activation(&activation.1));
        drop(first);
        drop(repeat);
        harness.owner.begin_close();
        let closing = service.snapshot();
        assert_eq!(closing.lifecycle, ServiceLifecycle::Closing);
        assert_eq!(closing.product_accounting.products_released, 0);
        assert!(
            !activation
                .0
                .binding
                .artifact
                .as_ref()
                .unwrap()
                .integer_packet()
                .unwrap()
                .execution()
                .is_empty()
        );
        drop(activation);
        let closed = service.snapshot();
        assert_eq!(closed.lifecycle, ServiceLifecycle::Closed);
        assert_eq!(closed.reservation, VmNativeTextReservation::empty());
        assert_eq!(closed.product_accounting.products_created, 1);
        assert_eq!(closed.product_accounting.products_released, 1);
        assert_eq!(
            closed
                .product_accounting
                .generation_owner_metadata_bytes_created,
            closed
                .product_accounting
                .generation_owner_metadata_bytes_released
        );
        assert_eq!(
            closed
                .product_accounting
                .binding_view_metadata_bytes_created,
            closed
                .product_accounting
                .binding_view_metadata_bytes_released
        );
        assert_eq!(
            closed.physical.binding_directory_bytes_created,
            closed.physical.binding_directory_bytes_released
        );
        assert!(closed.artifact_accounting.final_owner_terminals_conserve(0));
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn private_worker_owns_one_real_sealed_artifact_by_exact_digest() {
        let bif_table = Arc::new(BifTable::new());
        let plan = production_plan(&bif_table);
        let limits = plan.limits();
        let service = NativeCodeService::new_with_limits(Arc::clone(&plan), plan.limits());
        let module = lowered_fixture_module("fib", &bif_table);
        let expected_key = canonical_integer_build(&module, &bif_table, plan.runtime())
            .expect("canonical preparation remains defined")
            .expect("real raw fixture admits selected canonical entry")
            .key()
            .digest();

        let diagnostic = canonical_integer_build(&module, &bif_table, plan.runtime())
            .expect("canonical preparation remains defined")
            .expect("canonical selected region prepares")
            .emit(usize::try_from(declaration(limits).object_bytes().get()).expect("object limit"))
            .expect("canonical selected object emits");
        let loaded = load_static_module_artifact_for_store(
            diagnostic.artifact,
            &ArtifactAccountingScope::new(),
        )
        .expect("real selected object passes exact physical load and seal");
        drop(loaded);
        drop(diagnostic.statepoints);

        let waiter = pending(service.request_module(&module, &bif_table, declaration(limits)));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);

        let owned = service.snapshot();
        assert_eq!(owned.owned_entries, 1);
        assert_eq!(owned.artifact_accounting.successful_loads, 1);
        assert_eq!(owned.product_accounting.products_created, 1);
        assert_eq!(owned.product_accounting.products_released, 0);
        assert!(
            lock(&service.inner.state)
                .artifact_index
                .contains_key(&expected_key),
            "the owned store index uses the worker-produced exact artifact digest"
        );

        let retained = {
            let state = lock(&service.inner.state);
            let index = state.find_entry(match module.metadata.source_identity {
                BeamSourceIdentity::RawBeam(source) => source,
                BeamSourceIdentity::Synthetic => panic!("raw fixture"),
            });
            let index = index.expect("owned fixture entry");
            match &state.entry(index).state {
                EntryState::Owned { product, .. } => match &product.artifact {
                    Some(StoredArtifact::Production(owner)) => Arc::clone(owner),
                    _ => panic!("selected original packet owner"),
                },
                _ => panic!("owned fixture"),
            }
        };
        drop(waiter);
        service.close();
        assert_eq!(service.snapshot().lifecycle, ServiceLifecycle::Closing);
        assert_eq!(service.snapshot().product_accounting.products_released, 0);
        assert!(
            !retained
                .integer_packet()
                .expect("original packet remains live")
                .execution()
                .is_empty()
        );
        drop(retained);
        let closed = service.snapshot();
        assert_eq!(closed.reservation, VmNativeTextReservation::empty());
        assert_eq!(closed.product_accounting.products_created, 1);
        assert_eq!(closed.product_accounting.products_released, 1);
        assert_eq!(
            closed.product_accounting.text_mapped_bytes_created,
            closed.product_accounting.text_mapped_bytes_released
        );
        assert!(closed.artifact_accounting.load_terminals_conserve());
        assert!(closed.artifact_accounting.final_owner_terminals_conserve(0));
        assert!(closed.artifact_accounting.map_terminals_conserve(0, 0));
    }

    #[test]
    fn close_terminalizes_permit_held_build_before_late_artifact_drop() {
        let limits = limits(1, 1);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let drops = Arc::new(AtomicUsize::new(0));
        let (build, entered, release) = held_build(actual(), Arc::clone(&drops));
        let waiter =
            pending(service.submit(source(2), declaration(limits), WorkerBuild::Test(build)));
        entered
            .recv_timeout(Duration::from_secs(5))
            .expect("worker holds the admitted permit");

        service.close();
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::StoreClosed);
        let closing = service.snapshot();
        // Release the deterministic worker hold before assertions so a test
        // failure cannot strand service drop while it joins the worker.
        release_build(&release);
        assert_eq!(closing.lifecycle, ServiceLifecycle::Closing);
        assert_eq!(closing.building_entries, 0);
        assert_eq!(closing.reservation.entries(), 0);
        assert_eq!(closing.reservation.inflight_builds(), 0);
        assert_eq!(closing.reservation.total_joiners(), 0);
        assert_eq!(closing.live_outcomes, 0);
        assert_eq!(closing.live_permits, 1);
        assert_eq!(closing.counters.close_terminals, 1);
        assert_eq!(closing.product_accounting.products_created, 1);
        assert_eq!(closing.product_accounting.products_released, 0);

        await_drop(&drops, 1);
        await_closed(&service);
        assert_eq!(service.snapshot().product_accounting.products_released, 1);
        assert_eq!(service.snapshot().live_permits, 0);
        drop(waiter);
        assert_eq!(service.snapshot().lifecycle, ServiceLifecycle::Closed);
        assert_eq!(service.snapshot().counters.build_rejections, 1);
    }

    #[test]
    fn worker_failure_panic_and_final_insert_panic_each_resolve_once() {
        let limits = limits(2, 2);
        let service = NativeCodeService::new_with_limits(plan(), limits);

        let rejected = pending(service.submit(
            source(3),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Reject(NativeTextTerminal::BackendRejected)),
        ));
        assert_eq!(
            await_terminal(&rejected),
            NativeTextTerminal::BackendRejected
        );
        drop(rejected);

        let panicked = pending(service.submit(
            source(4),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Panic),
        ));
        assert_eq!(
            await_terminal(&panicked),
            NativeTextTerminal::WorkerPanicked
        );
        drop(panicked);

        let drops = Arc::new(AtomicUsize::new(0));
        let insert_panicked = pending(service.submit(
            source(5),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Complete {
                actual: actual(),
                drops: Arc::clone(&drops),
                panic_before_insert: true,
            }),
        ));
        assert_eq!(
            await_terminal(&insert_panicked),
            NativeTextTerminal::WorkerPanicked
        );
        await_drop(&drops, 1);
        drop(insert_panicked);

        let snapshot = service.snapshot();
        assert_eq!(snapshot.counters.builders_admitted, 3);
        assert_eq!(snapshot.counters.build_rejections, 3);
        assert_eq!(snapshot.counters.worker_panics, 2);
        assert_eq!(snapshot.reservation, VmNativeTextReservation::empty());
        service.close();
    }

    #[test]
    fn worker_unavailable_terminal_releases_admission_without_stale_indexes() {
        let limits = limits(1, 1);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        service.disconnect_worker();
        let waiter = pending(service.submit(
            source(13),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Panic),
        ));

        assert_terminal_conserved(&service, waiter, NativeTextTerminal::WorkerUnavailable, 0);
        assert_eq!(service.snapshot().counters.worker_refusals, 1);
        service.close();
    }

    #[test]
    fn actual_exceeds_declaration_drops_product_and_clears_indexes() {
        let limits = limits(1, 1);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let drops = Arc::new(AtomicUsize::new(0));
        let oversized = BuildActual {
            retained: VmNativeTextRetainedActual::new(9, 4, 4)
                .expect("oversized test actual still has a checked sum"),
            object_bytes: 12,
            transient_build_bytes: 24,
        };
        let waiter = pending(service.submit(
            source(14),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Complete {
                actual: oversized,
                drops: Arc::clone(&drops),
                panic_before_insert: false,
            }),
        ));

        assert_terminal_conserved(
            &service,
            waiter,
            NativeTextTerminal::ActualExceedsDeclaration,
            1,
        );
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        let accounting = service.snapshot().product_accounting;
        assert_eq!(accounting.historical_transient_peak_samples, 1);
        assert_eq!(
            accounting.historical_transient_peak_bytes,
            oversized.transient_build_bytes
        );
        service.close();
    }

    #[test]
    fn synthetic_source_is_rejected_before_admission_or_indexing() {
        let bif_table = Arc::new(BifTable::new());
        let limits = limits(1, 1);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let request = service.request_module(
            &empty_module(BeamSourceIdentity::Synthetic),
            &bif_table,
            declaration(limits),
        );

        assert!(matches!(
            request,
            NativeTextRequest::Bypass(NativeTextTerminal::InvalidSourceIdentity)
        ));
        let snapshot = service.snapshot();
        assert_eq!(snapshot.reservation, VmNativeTextReservation::empty());
        assert_eq!(snapshot.live_outcomes, 0);
        assert_eq!(
            snapshot.product_accounting,
            BuildProductAccountingSnapshot::default()
        );
        assert_eq!(snapshot.counters.invalid_source_refusals, 1);
        let state = lock(&service.inner.state);
        assert!(state.source_index.is_empty());
        assert!(state.artifact_index.is_empty());
        drop(state);
        service.close();
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn no_definition_terminal_releases_admission_without_a_product() {
        let bif_table = Arc::new(BifTable::new());
        let plan = production_plan(&bif_table);
        let limits = plan.limits();
        let service = NativeCodeService::new_with_limits(plan, limits);
        let request = service.request_module(
            &empty_module(BeamSourceIdentity::RawBeam(source(15))),
            &bif_table,
            declaration(limits),
        );
        assert!(matches!(
            request,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        assert_eq!(
            service.snapshot().reservation,
            VmNativeTextReservation::empty()
        );

        assert_eq!(
            service.snapshot().artifact_accounting,
            TextArtifactAccountingObservation::default()
        );
        service.close();
    }

    #[test]
    fn permit_abandonment_duplicate_completion_and_capacity_refusal_conserve() {
        let limits = limits(1, 1);
        let service = NativeCodeService::new_with_limits(plan(), limits);

        let abandoned = pending(service.inner.admit(source(6), declaration(limits)));
        let permit = service
            .inner
            .permit(source(6))
            .expect("admitted build has one permit");
        drop(permit);
        assert_eq!(await_terminal(&abandoned), NativeTextTerminal::Abandoned);
        drop(abandoned);

        let duplicate_waiter = pending(service.inner.admit(source(7), declaration(limits)));
        let first = service
            .inner
            .permit(source(7))
            .expect("admitted build has one permit");
        let second = service
            .inner
            .permit(source(7))
            .expect("fault test duplicates the permit before completion");
        let first_drops = Arc::new(AtomicUsize::new(0));
        FinalInsertGuard::new(
            first,
            BuildProduct::new(
                source(7),
                ArtifactKeyDigest::new(source(7).into_bytes()),
                StoredArtifact::Test(TestArtifact {
                    drops: Arc::clone(&first_drops),
                }),
                actual(),
                service.inner.product_accounting.clone(),
            ),
        )
        .insert()
        .expect("first completion owns the artifact");
        let duplicate_drops = Arc::new(AtomicUsize::new(0));
        assert_eq!(
            FinalInsertGuard::new(
                second,
                BuildProduct::new(
                    source(7),
                    ArtifactKeyDigest::new(source(7).into_bytes()),
                    StoredArtifact::Test(TestArtifact {
                        drops: Arc::clone(&duplicate_drops),
                    }),
                    actual(),
                    service.inner.product_accounting.clone(),
                ),
            )
            .insert(),
            Err(NativeTextTerminal::Abandoned)
        );
        assert_eq!(duplicate_drops.load(Ordering::Relaxed), 1);
        assert_eq!(await_terminal(&duplicate_waiter), NativeTextTerminal::Owned);
        drop(duplicate_waiter);

        match service.submit(
            source(8),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Panic),
        ) {
            NativeTextRequest::Bypass(NativeTextTerminal::Capacity(
                VmNativeTextBudgetDimension::Entries,
            )) => {}
            _ => panic!("owned entry must refuse a distinct source at the entry cap"),
        }
        let before_close = service.snapshot();
        assert_eq!(before_close.counters.build_successes, 1);
        assert_eq!(before_close.counters.build_rejections, 1);
        assert_eq!(before_close.counters.capacity_refusals, 1);
        service.close();
        assert_eq!(first_drops.load(Ordering::Relaxed), 1);
        assert_eq!(
            service.snapshot().reservation,
            VmNativeTextReservation::empty()
        );
    }

    #[test]
    fn equal_sources_in_two_vms_keep_stores_and_accounting_isolated() {
        let limits = limits(1, 1);
        let first = NativeCodeService::new_with_limits(plan(), limits);
        let second = NativeCodeService::new_with_limits(plan(), limits);
        assert!(!Arc::ptr_eq(&first.inner, &second.inner));
        assert!(!Arc::ptr_eq(
            &first.inner.product_accounting.snapshot,
            &second.inner.product_accounting.snapshot
        ));

        let first_drops = Arc::new(AtomicUsize::new(0));
        let second_drops = Arc::new(AtomicUsize::new(0));
        let first_waiter = pending(first.submit(
            source(9),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Complete {
                actual: actual(),
                drops: Arc::clone(&first_drops),
                panic_before_insert: false,
            }),
        ));
        let second_waiter = pending(second.submit(
            source(9),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Complete {
                actual: actual(),
                drops: Arc::clone(&second_drops),
                panic_before_insert: false,
            }),
        ));
        assert_eq!(await_terminal(&first_waiter), NativeTextTerminal::Owned);
        assert_eq!(await_terminal(&second_waiter), NativeTextTerminal::Owned);
        assert_eq!(first.snapshot().owned_entries, 1);
        assert_eq!(second.snapshot().owned_entries, 1);

        drop(first_waiter);
        first.close();
        assert_eq!(first_drops.load(Ordering::Relaxed), 1);
        assert_eq!(second_drops.load(Ordering::Relaxed), 0);
        assert_eq!(second.snapshot().owned_entries, 1);
        drop(second_waiter);
        second.close();
        assert_eq!(second_drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn cancelled_waiter_releases_after_its_build_terminalizes() {
        let limits = limits(1, 1);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let waiter = pending(service.inner.admit(source(10), declaration(limits)));
        let permit = service
            .inner
            .permit(source(10))
            .expect("admitted build has one permit");

        drop(waiter);
        let waiting_for_terminal = service.snapshot();
        assert_eq!(waiting_for_terminal.live_outcomes, 1);
        assert_eq!(waiting_for_terminal.reservation.total_joiners(), 0);
        drop(permit);

        let terminal = service.snapshot();
        assert_eq!(terminal.live_outcomes, 0);
        assert_eq!(terminal.reservation, VmNativeTextReservation::empty());
        assert_eq!(terminal.counters.abandoned_builds, 1);
    }

    #[test]
    fn teardown_terminal_survives_the_service_owner() {
        let limits = limits(2, 2);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let physical = lock(&service.inner.state).physical.clone();
        let service_inner = Arc::downgrade(&service.inner);
        let drops = Arc::new(AtomicUsize::new(0));
        let owned = pending(service.submit(
            source(11),
            declaration(limits),
            WorkerBuild::Test(TestBuild::Complete {
                actual: actual(),
                drops: Arc::clone(&drops),
                panic_before_insert: false,
            }),
        ));
        assert_eq!(await_terminal(&owned), NativeTextTerminal::Owned);
        let pending = pending(service.inner.admit(source(12), declaration(limits)));

        service.close();
        await_closed(&service);
        assert_eq!(
            owned.resolution(),
            WaitResolution::Terminal(NativeTextTerminal::Owned)
        );
        assert_eq!(
            pending.resolution(),
            WaitResolution::Terminal(NativeTextTerminal::StoreClosed)
        );
        let closed = service.snapshot();
        assert_eq!(closed.lifecycle, ServiceLifecycle::Closed);
        assert_eq!(closed.reservation, VmNativeTextReservation::empty());
        assert_eq!(closed.building_entries, 0);
        assert_eq!(closed.owned_entries, 0);
        assert_eq!(closed.live_outcomes, 0);
        assert_eq!(closed.product_accounting.products_created, 1);
        assert_eq!(closed.product_accounting.products_released, 1);
        assert_eq!(
            closed.product_accounting.text_mapped_bytes_created,
            closed.product_accounting.text_mapped_bytes_released
        );
        assert_eq!(
            closed.product_accounting.material_mapped_bytes_created,
            closed.product_accounting.material_mapped_bytes_released
        );
        assert_eq!(
            closed.product_accounting.metadata_bytes_created,
            closed.product_accounting.metadata_bytes_released
        );
        assert_eq!(
            closed.product_accounting.historical_transient_peak_samples,
            1
        );
        assert_eq!(
            closed.product_accounting.historical_transient_peak_bytes,
            actual().transient_build_bytes
        );
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(
            closed.artifact_accounting,
            TextArtifactAccountingObservation::default()
        );

        drop(service);
        assert!(
            service_inner.upgrade().is_none(),
            "inert receipts pin no service, store, worker, or accounting owner"
        );
        assert_eq!(
            owned.resolution(),
            WaitResolution::Terminal(NativeTextTerminal::Owned)
        );
        assert_eq!(
            pending.resolution(),
            WaitResolution::Terminal(NativeTextTerminal::StoreClosed)
        );
        let owner_gone = physical.snapshot();
        assert_eq!(
            owner_gone.entry_slot_payload_bytes_created,
            owner_gone.entry_slot_payload_bytes_released
        );
        assert_eq!(
            owner_gone.outcome_slot_payload_bytes_created,
            owner_gone.outcome_slot_payload_bytes_released
        );
        drop(owned);
        drop(pending);
    }

    #[test]
    fn fixed_entry_and_outcome_slot_vectors_are_accounted_until_state_drop() {
        let limits = limits(2, 2);
        let service = NativeCodeService::new_with_limits(plan(), limits);
        let physical = lock(&service.inner.state).physical.clone();
        let live = physical.snapshot();
        assert!(live.entry_slot_payload_bytes_created > 0);
        assert!(live.outcome_slot_payload_bytes_created > 0);
        assert_eq!(live.entry_slot_payload_bytes_released, 0);
        assert_eq!(live.outcome_slot_payload_bytes_released, 0);
        assert_eq!(live.entry_slot_capacity, 2);
        assert_eq!(live.outcome_slot_capacity, 2);
        assert_eq!(live.free_entry_slot_capacity, 2);
        assert_eq!(live.free_outcome_slot_capacity, 2);
        assert_eq!(live.outcome_receipt_allocation_ceiling, 2);
        assert_eq!(
            live.outcome_receipt_bytes,
            StoreByteMeasurement::Unavailable(
                StoreByteUnavailableReason::OutcomeReceiptArcAllocation
            )
        );
        assert_eq!(
            live.source_index_bucket_bytes,
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::HashMapBucketAllocation)
        );
        assert_eq!(
            live.artifact_index_bucket_bytes,
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::HashMapBucketAllocation)
        );
        assert_eq!(
            live.free_entry_slot_bytes,
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::FreeSlotVectorAllocation)
        );
        assert_eq!(
            live.free_outcome_slot_bytes,
            StoreByteMeasurement::Unavailable(StoreByteUnavailableReason::FreeSlotVectorAllocation)
        );
        assert_eq!(
            live.allocator_and_container_overhead_bytes,
            StoreByteMeasurement::Unavailable(
                StoreByteUnavailableReason::AllocatorAndContainerOverhead
            )
        );
        let service_snapshot = service.snapshot();
        assert_eq!(service_snapshot.physical, live);
        assert_eq!(
            service_snapshot.artifact_accounting,
            TextArtifactAccountingObservation::default()
        );

        drop(service);
        let released = physical.snapshot();
        assert_eq!(
            released.entry_slot_payload_bytes_created,
            released.entry_slot_payload_bytes_released
        );
        assert_eq!(
            released.outcome_slot_payload_bytes_created,
            released.outcome_slot_payload_bytes_released
        );
    }
    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(miri),
        feature = "execution-word-jit",
        feature = "test-observability"
    ))]
    #[test]
    fn real_scalar_binary_helper_continues_and_refuses_nonsmall_before_match() {
        use crate::execution_word_lowering::scalar_binary_adapter::test_fault::{self, Fault};
        use dreamvm_ir::Instruction;
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        use erly_etf::Term;

        enum Outcome {
            Returned(Term),
            Protocol,
            ContainedPanic,
        }

        fn run(
            head_name: &str,
            binary: Term,
            fault: Option<Fault>,
        ) -> (Outcome, execution_word_invocation::observation::Counts) {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let plan = production_plan(&bifs);
            let module = lowered_fixture_module("binary_match_admission", &bifs);
            let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
                panic!("real fixture must have a BEAM source");
            };
            let head = module
                .functions
                .iter()
                .find(|head| {
                    head.arity == 2
                        && module
                            .atom_image
                            .get(head.name)
                            .is_some_and(|name| name.as_str() == head_name)
                })
                .expect("fixture has the selected recursive head");
            let entry_ip = *module.label_offsets.get(&head.entry).expect("head entry");
            let (start, end) = crate::compiler::function_instruction_range(&module, head);
            let starts: Vec<_> = (start..end)
                .filter_map(|ip| match &module.instructions[ip] {
                    Instruction::BsStartMatch3 { .. } => Some(3),
                    Instruction::BsStartMatch4 { .. } => Some(4),
                    _ => None,
                })
                .collect();
            let expected_start = if matches!(head_name, "scalar_fields" | "scalar_tag") {
                4
            } else {
                3
            };
            assert_eq!(
                starts,
                [expected_start],
                "fixture must retain the intended start opcode"
            );
            let match_ip = (start..end)
                .find(|&ip| matches!(module.instructions[ip], Instruction::BsMatch { .. }))
                .expect("fixture head contains its original match");
            if head_name == "scalar_pair" {
                let Instruction::BsMatch { commands, .. } = &module.instructions[match_ip] else {
                    unreachable!()
                };
                let widths: Vec<_> = commands
                    .iter()
                    .filter_map(|command| match command {
                        dreamvm_ir::BsMatchCommand::Integer { size, unit, .. } => {
                            Some(*size * u64::from(*unit))
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    widths,
                    [8, 60],
                    "Small scratch must precede non-Small fallback"
                );
            }
            if head_name == "scalar_tag" {
                let Instruction::BsMatch { commands, .. } = &module.instructions[match_ip] else {
                    unreachable!()
                };
                let integer = commands
                    .iter()
                    .position(|command| {
                        matches!(
                            command,
                            dreamvm_ir::BsMatchCommand::Integer {
                                size: 8,
                                unit: 1,
                                ..
                            }
                        )
                    })
                    .expect("match extracts its first field");
                let equal = commands
                    .iter()
                    .position(|command| {
                        matches!(
                            command,
                            dreamvm_ir::BsMatchCommand::Eq { bits: 3, value: 7 }
                        )
                    })
                    .expect("match has its later literal comparison");
                assert!(integer < equal, "mismatch must follow an extraction");
            }
            let match_source = dreamvm_ir::InstructionSource {
                function: dreamvm_ir::FunctionSourceIdentity {
                    module: module.semantic_identity(),
                    entry: head.entry,
                },
                offset: dreamvm_ir::InstructionOffset::new(match_ip),
            };
            let (construction, provider) =
                execution_word_invocation::build_selected_integer((*plan).clone());
            let service = provider.upgrade().expect("native service");
            let request = service.request_integer_head(
                &module,
                entry_ip,
                head.arity,
                &bifs,
                declaration(plan.limits()),
            );
            let waiter = match request {
                NativeTextRequest::Pending(waiter) => waiter,
                NativeTextRequest::Owned => {
                    panic!("{head_name}: unexpectedly owned before submission")
                }
                NativeTextRequest::Bypass(reason) => {
                    let preparation = PreparedIntegerTextArtifactBuild::prepare(
                        &module,
                        head,
                        &bifs,
                        plan.runtime().clone(),
                    )
                    .err();
                    panic!(
                        "{head_name}: admission bypassed: {reason:?}, preparation: {preparation:?}"
                    );
                }
            };
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
            let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                std::iter::empty::<(String, String)>(),
            ));
            let mut scheduler = Scheduler::with_environment_and_native_code_service(
                dreamvm_atom_table::AtomTable::default(),
                bifs,
                environment,
                construction,
            )
            .expect("native scheduler");
            let activated = scheduler
                .activate_portable_module(module)
                .expect("fixture activation");
            let callable = scheduler
                .code_server()
                .admit_current_module(&Atom::known("binary_match_admission"))
                .expect("exact fixture generation");
            assert!(service.integer_entry_ready(&callable, entry_ip, 2));
            let function = scheduler.atom_table().intern(head_name).expect("head atom");
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[binary, Term::Integer(0)])
                .expect("direct fixture entry");
            let pid = scheduler
                .try_spawn_activated_boot_driver(activated, entry)
                .expect("fixture process");
            execution_word_invocation::observation::begin(source, 256);
            let _fault_guard = fault.map(|fault| test_fault::arm(match_source, fault));
            for _ in 0..10000 {
                let step = scheduler.run_one();
                let observed = execution_word_invocation::observation::snapshot();
                if matches!(fault, Some(Fault::Panic))
                    && observed.scalar_panic_incidents != 0
                    && !scheduler.test_contains_resident(&pid)
                {
                    assert!(
                        !matches!(&step, RunResult::Exited(owner, SchedulerExitReason::Normal, _) if owner == &pid),
                        "a contained callback panic cannot complete normally"
                    );
                    return (Outcome::ContainedPanic, observed);
                }
                match step {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == pid =>
                    {
                        let result = dreamvm_etf::owned_to_etf(value).expect("portable result");
                        return (
                            Outcome::Returned(result),
                            execution_word_invocation::observation::snapshot(),
                        );
                    }
                    RunResult::Exited(owner, SchedulerExitReason::Abnormal(_), _)
                        if owner == pid =>
                    {
                        return (
                            Outcome::Protocol,
                            execution_word_invocation::observation::snapshot(),
                        );
                    }
                    RunResult::Exception(owner, _) if owner == pid => {
                        return (
                            Outcome::Protocol,
                            execution_word_invocation::observation::snapshot(),
                        );
                    }
                    _ => {}
                }
            }
            panic!("bounded scalar fixture did not finish");
        }

        let mut words = Vec::new();
        for _ in 0..1024 {
            words.extend_from_slice(&[0, 0, 0, 1]);
        }
        let (value, observed) = run("scalar_words", Term::Binary(words.clone()), None);
        assert!(matches!(value, Outcome::Returned(Term::Integer(1024))));
        assert!(observed.scalar_start_success > 0, "{observed:?}");
        assert!(observed.scalar_match_success > 0, "{observed:?}");
        assert!(observed.scalar_match_mismatch > 0, "{observed:?}");
        assert_eq!(observed.scalar_match_before, 0, "{observed:?}");
        assert!(
            observed.scalar_host_exits <= 1,
            "only initial context creation may exit: {observed:?}"
        );

        let (value, observed) = run("scalar_fields", Term::Binary(vec![0b1011_0111; 512]), None);
        assert!(matches!(value, Outcome::Returned(Term::Integer(93_696))));
        assert!(
            observed.scalar_start_success > 0,
            "StartMatch4 must continue: {observed:?}"
        );
        assert!(
            observed.scalar_match_success > 0,
            "both extracted fields must continue: {observed:?}"
        );
        assert!(observed.scalar_match_mismatch > 0, "{observed:?}");
        assert_eq!(observed.scalar_match_before, 0, "{observed:?}");
        assert!(observed.scalar_host_exits <= 1, "{observed:?}");

        let mut wide = vec![0_u8; 15 * 64];
        for pair in 0..64 {
            for (field, value) in [17_u64, 1_u64 << 59].into_iter().enumerate() {
                for bit in 0..60 {
                    if value & (1 << (59 - bit)) != 0 {
                        let index = pair * 120 + field * 60 + bit;
                        wide[index / 8] |= 1 << (7 - index % 8);
                    }
                }
            }
        }
        let (value, observed) = run("scalar_wide", Term::Binary(wide), None);
        let Outcome::Returned(value) = value else {
            panic!("wide match did not return")
        };
        assert_eq!(
            value,
            Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: (1_u64 << 59).to_le_bytes().to_vec(),
            })
        );
        assert!(
            observed.scalar_match_success > 0,
            "Small extraction must enter: {observed:?}"
        );
        assert!(
            observed.scalar_match_before > 0,
            "non-Small extraction must fall back: {observed:?}"
        );
        assert!(
            observed.scalar_host_exits > 0,
            "fallback must reach the original instruction: {observed:?}"
        );

        let mut pairs = vec![0_u8; 17 * 64];
        for pair in 0..64 {
            let mut cursor = pair * 136;
            for (value, width) in [(1_u64, 8), (17, 60), (2, 8), (1_u64 << 59, 60)] {
                for bit in 0..width {
                    if value & (1 << (width - 1 - bit)) != 0 {
                        let index = cursor + bit;
                        pairs[index / 8] |= 1 << (7 - index % 8);
                    }
                }
                cursor += width;
            }
        }
        let (value, observed) = run("scalar_pair", Term::Binary(pairs), None);
        assert!(matches!(value, Outcome::Returned(Term::Integer(1280))));
        assert!(observed.scalar_match_success > 0, "{observed:?}");
        assert!(
            observed.scalar_match_before > 0,
            "partial scratch must fall back: {observed:?}"
        );
        assert!(
            observed.scalar_before_cursor_preserved > 0,
            "original cursor must survive fallback: {observed:?}"
        );
        assert_eq!(
            observed.scalar_before_cursor_preserved, observed.scalar_match_before,
            "every observed fallback preserves its original cursor: {observed:?}"
        );
        assert_eq!(observed.scalar_before_cursor_failed, 0, "{observed:?}");
        assert!(observed.scalar_host_exits > 0, "{observed:?}");

        let mut tag = vec![0_u8; 46];
        let mut cursor = 0;
        let fields = std::iter::repeat_n((1_u64, 7_u64), 32).chain([(2, 3)]);
        for (first, suffix) in fields {
            for (value, width) in [(first, 8), (suffix, 3)] {
                for bit in 0..width {
                    if value & (1 << (width - 1 - bit)) != 0 {
                        let index = cursor + bit;
                        tag[index / 8] |= 1 << (7 - index % 8);
                    }
                }
                cursor += width;
            }
        }
        let tag = Term::BitBinary(erly_etf::BitBinary::new(tag, 3).expect("363-bit source"));
        let (value, observed) = run("scalar_tag", tag, None);
        assert!(matches!(
            value,
            Outcome::Returned(Term::SmallInteger(32) | Term::Integer(32))
        ));
        assert!(observed.scalar_match_success > 0, "{observed:?}");
        assert!(
            observed.scalar_match_mismatch > 0,
            "late comparison must mismatch: {observed:?}"
        );
        assert!(
            observed.scalar_mismatch_cursor_preserved > 0,
            "original cursor must survive mismatch: {observed:?}"
        );
        assert_eq!(
            observed.scalar_mismatch_cursor_preserved, observed.scalar_match_mismatch,
            "every observed mismatch preserves its original cursor: {observed:?}"
        );
        assert_eq!(observed.scalar_mismatch_cursor_failed, 0, "{observed:?}");
        assert!(
            observed.scalar_host_exits <= 1,
            "mismatch must branch in the body: {observed:?}"
        );

        let (protocol, observed) = run(
            "scalar_words",
            Term::Binary(words.clone()),
            Some(Fault::Protocol),
        );
        assert!(
            matches!(protocol, Outcome::Protocol),
            "a protocol fault cannot retry bytecode"
        );
        assert_eq!(observed.scalar_protocol_incidents, 1, "{observed:?}");
        assert_eq!(observed.scalar_panic_incidents, 0, "{observed:?}");

        let (panic, observed) = run("scalar_words", Term::Binary(words), Some(Fault::Panic));
        assert!(
            matches!(panic, Outcome::ContainedPanic),
            "the scheduler must contain the panic and retire the original resident"
        );
        assert_eq!(observed.scalar_protocol_incidents, 0, "{observed:?}");
        assert_eq!(observed.scalar_panic_incidents, 1, "{observed:?}");
    }
}
