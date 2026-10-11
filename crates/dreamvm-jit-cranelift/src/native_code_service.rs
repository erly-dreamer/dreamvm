//! VM-local ownership of sealed native text and exact generation bindings.
//!
//! Each runtime factory builds one lifecycle service. The selected executor
//! holds a weak handle to that same owner, submits bounded preparation and
//! binds retained artifacts under the original CodeServer. Machine invocation
//! stays private to the direct feature and original scheduler run capsule.
//! Close retires directories while active owners retain their exact products.

#[cfg(feature = "execution-word-jit")]
mod execution_word_invocation;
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

use crate::safe_artifact_loader::{
    ArtifactAccountingScope, TextArtifact, budget_actuals, load_static_module_artifact_for_store,
    text_artifact_digest,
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
    #[cfg(feature = "scoped-term-control-jit")]
    canonical: Option<ArtifactKeyDigest>,
    #[cfg(feature = "scoped-term-control-jit")]
    term_head: Option<(usize, u32)>,
    #[cfg(feature = "scoped-term-control-jit")]
    counter_loop_head: Option<(usize, u32)>,
}
impl AdmissionIdentity {
    fn integer(source: RawBeamSha256) -> Self {
        Self {
            source,
            #[cfg(feature = "scoped-term-control-jit")]
            canonical: None,
            #[cfg(feature = "scoped-term-control-jit")]
            term_head: None,
            #[cfg(feature = "scoped-term-control-jit")]
            counter_loop_head: None,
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
#[cfg(feature = "execution-word-jit")]
#[derive(Clone, Copy)]
enum ColdEntryPolicy {
    Observing,
    Pending,
    InterpreterOnly,
    NoDefinitions,
}
#[cfg(feature = "execution-word-jit")]
struct ColdEntryObservation {
    #[cfg(feature = "scoped-term-control-jit")]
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
        #[cfg(feature = "scoped-term-control-jit")]
        {
            self.product
        }
        #[cfg(not(feature = "scoped-term-control-jit"))]
        {
            dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerAbi20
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
        dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerAbi20,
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

enum SelectedPacket {
    Integer(OwnedIntegerRecursionStatepoints),
    #[cfg(feature = "scoped-term-control-jit")]
    Term(dreamvm_native_statepoint::TermControlPlan),
    #[cfg(feature = "scoped-term-control-jit")]
    CounterLoop(crate::compiler::counter_loop_text_provider::CounterLoopArtifactPacket),
}
impl SelectedPacket {
    fn retained_heap_bytes(&self) -> Option<u64> {
        match self {
            Self::Integer(packet) => packet.retained_heap_bytes(),
            #[cfg(feature = "scoped-term-control-jit")]
            Self::Term(packet) => packet.retained_heap_bytes(),
            #[cfg(feature = "scoped-term-control-jit")]
            Self::CounterLoop(packet) => packet.plan.retained_heap_bytes(),
        }
    }
    fn bind(&self, module: &DreamModule) -> Result<(), SelectedBindingError> {
        match self {
            Self::Integer(packet) => {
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
            #[cfg(feature = "scoped-term-control-jit")]
            Self::CounterLoop(packet) => {
                packet
                    .plan
                    .execution()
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
    actual: BuildActual,
    accounting: BuildProductAccounting,
    retirement: Mutex<Option<Arc<ServiceInner>>>,
}
impl SelectedArtifactOwner {
    fn integer_packet(&self) -> Option<&OwnedIntegerRecursionStatepoints> {
        match self.packet.as_ref()? {
            SelectedPacket::Integer(packet) => Some(packet),
            #[cfg(feature = "scoped-term-control-jit")]
            SelectedPacket::Term(_) | SelectedPacket::CounterLoop(_) => None,
        }
    }
    #[cfg(feature = "scoped-term-control-jit")]
    fn term_packet(&self) -> Option<&dreamvm_native_statepoint::TermControlPlan> {
        match self.packet.as_ref()? {
            SelectedPacket::Term(packet) => Some(packet),
            SelectedPacket::Integer(_) | SelectedPacket::CounterLoop(_) => None,
        }
    }
    #[cfg(feature = "scoped-term-control-jit")]
    fn counter_loop_packet(
        &self,
    ) -> Option<&crate::compiler::counter_loop_text_provider::CounterLoopArtifactPacket> {
        match self.packet.as_ref()? {
            SelectedPacket::CounterLoop(packet) => Some(packet),
            SelectedPacket::Integer(_) | SelectedPacket::Term(_) => None,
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
    #[cfg(feature = "scoped-term-control-jit")]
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
            #[cfg(feature = "scoped-term-control-jit")]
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

    #[cfg(feature = "scoped-term-control-jit")]
    fn find_term_head(&self, source: RawBeamSha256, entry_ip: usize, arity: u32) -> Option<usize> {
        #[cfg(test)]
        TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS
            .set(TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS.get().saturating_add(1));
        if self.occupied_term_entries == 0 {
            return None;
        }
        self.entries.iter().position(|slot| {
            slot.as_ref().is_some_and(|entry| {
                entry.identity.source == source
                    && entry.identity.canonical.is_some()
                    && entry.identity.term_head == Some((entry_ip, arity))
            })
        })
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn find_counter_loop_head(
        &self,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
    ) -> Option<usize> {
        #[cfg(test)]
        TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS
            .set(TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS.get().saturating_add(1));
        self.entries.iter().position(|slot| {
            slot.as_ref().is_some_and(|entry| {
                entry.identity.source == source
                    && entry.identity.canonical.is_some()
                    && entry.identity.counter_loop_head == Some((entry_ip, arity))
            })
        })
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn find_term_control_heads(
        &self,
        source: RawBeamSha256,
        entry_ip: usize,
        arity: u32,
    ) -> (Option<usize>, Option<usize>) {
        #[cfg(test)]
        TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS
            .set(TERM_CONTROL_HEAD_DIRECTORY_LOOKUPS.get().saturating_add(1));
        let mut term = None;
        let mut counter_loop = None;
        for (index, slot) in self.entries.iter().enumerate() {
            let Some(entry) = slot.as_ref() else {
                continue;
            };
            if entry.identity.source != source || entry.identity.canonical.is_none() {
                continue;
            }
            if term.is_none() && entry.identity.term_head == Some((entry_ip, arity)) {
                term = Some(index);
            }
            if counter_loop.is_none() && entry.identity.counter_loop_head == Some((entry_ip, arity))
            {
                counter_loop = Some(index);
            }
            if term.is_some() && counter_loop.is_some() {
                break;
            }
        }
        (term, counter_loop)
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn counter_loop_artifact_key(
        &self,
        index: usize,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
    ) -> Option<ArtifactKeyDigest> {
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return None;
        };
        let entry = self.entry(index);
        if entry.identity.source != source
            || entry.identity.counter_loop_head != Some((entry_ip, arity))
        {
            return None;
        }
        let key = entry.identity.canonical?;
        let EntryState::Owned {
            artifact_key,
            product,
        } = &entry.state
        else {
            return None;
        };
        if *artifact_key != key {
            return None;
        }
        let Some(StoredArtifact::Production(artifact)) = &product.artifact else {
            return None;
        };
        let (Some(packet), Some(text)) = (artifact.counter_loop_packet(), artifact.text.as_ref())
        else {
            return None;
        };
        let head = module.function_at_ip(entry_ip)?;
        if head.arity != arity
            || module.label_offsets.get(&head.entry) != Some(&entry_ip)
            || packet.plan.execution().source.entry != head.entry
            || text.qualified_counter_loop_entry(packet).is_none()
        {
            return None;
        }
        Some(key)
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
        #[cfg(feature = "scoped-term-control-jit")]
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
        #[cfg(feature = "scoped-term-control-jit")]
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
        #[cfg(feature = "scoped-term-control-jit")]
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
        #[cfg(feature = "scoped-term-control-jit")]
        let term_entries_drained = self.occupied_term_entries == 0;
        #[cfg(not(feature = "scoped-term-control-jit"))]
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
    state: Mutex<StoreState>,
}

impl ServiceInner {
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
            binding
                .generation
                .as_ref()
                .expect("admitted view retains its generation owner")
                .arm_retirement(Arc::clone(self));
            binding.arm_retirement(Arc::clone(self));
            drop(binding);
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
            state.complete(permit.source, permit.attempt, product)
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

struct ProductionBuildRequest {
    source: RawBeamSha256,
    prepared: PreparedIntegerTextArtifactBuild,
}

#[allow(
    clippy::large_enum_variant,
    reason = "Both bounded cold prepared products retain their original payload; boxing adds a separate allocation and accounting owner"
)]
enum WorkerBuild {
    Production(ProductionBuildRequest),
    #[cfg(feature = "scoped-term-control-jit")]
    TermProduction {
        source: RawBeamSha256,
        prepared: crate::compiler::term_text_provider::PreparedTermTextArtifactBuild,
    },
    #[cfg(feature = "scoped-term-control-jit")]
    CounterLoopProduction {
        source: RawBeamSha256,
        prepared: crate::compiler::counter_loop_text_provider::PreparedCounterLoopTextArtifactBuild,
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
    #[allow(dead_code)]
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
            WorkerBuild::Production(ProductionBuildRequest { source, prepared }),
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
    fn request_counter_loop_head(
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
            let state = lock(&self.inner.state);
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
        let prepared = match crate::compiler::counter_loop_text_provider::
            PreparedCounterLoopTextArtifactBuild::prepare(
                module,
                head,
                bifs,
                self.inner.plan.runtime().clone(),
            ) {
            Ok(prepared) => prepared,
            Err(crate::compiler::counter_loop_text_provider::CounterLoopTextProviderError::Source(
                dreamvm_native_statepoint::CounterLoopRejection::Unsupported
                | dreamvm_native_statepoint::CounterLoopRejection::Initialization,
            )) => return NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions),
            Err(_) => return NativeTextRequest::Bypass(NativeTextTerminal::BackendRejected),
        };
        self.submit(
            source,
            declaration,
            WorkerBuild::CounterLoopProduction { source, prepared },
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

        let abi30 = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;
        let abi31 = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlCounterLoopAbi31;
        let has_no_definitions = |product| {
            let range = cold_product_range(&state.cold_entries, source, entry_ip, arity, product);
            state.cold_entries[range].iter().flatten().any(|row| {
                row.generation.matches(callable)
                    && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
            })
        };
        // A complete refusal for both products in this exact generation
        // proves that directory discovery cannot make either route ready.
        if has_no_definitions(abi30) && has_no_definitions(abi31) {
            return false;
        }

        let (term_index, counter_loop_index) =
            state.find_term_control_heads(source, entry_ip, arity);
        if counter_loop_index.is_some_and(|index| {
            state
                .counter_loop_artifact_key(index, module, entry_ip, arity)
                .is_some()
        }) {
            return true;
        }
        term_index.is_some_and(|index| state.term_entry_ready(index, module, entry_ip, arity))
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn counter_loop_artifact_key(
        &self,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
    ) -> Option<ArtifactKeyDigest> {
        let module = callable.module().module();
        let BeamSourceIdentity::RawBeam(source) = module.metadata.source_identity else {
            return None;
        };
        let state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return None;
        }
        let index = state.find_counter_loop_head(source, entry_ip, arity)?;
        state.counter_loop_artifact_key(index, module, entry_ip, arity)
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

    fn submit(
        &self,
        source: RawBeamSha256,
        declaration: VmNativeTextPrebuildDeclaration,
        build: WorkerBuild,
    ) -> NativeTextRequest {
        let identity = match &build {
            #[cfg(feature = "scoped-term-control-jit")]
            WorkerBuild::TermProduction { prepared, .. } => AdmissionIdentity {
                source,
                canonical: Some(prepared.key().digest()),
                term_head: Some(prepared.entry_shape()),
                counter_loop_head: None,
            },
            #[cfg(feature = "scoped-term-control-jit")]
            WorkerBuild::CounterLoopProduction { prepared, .. } => AdmissionIdentity {
                source,
                canonical: Some(prepared.key().digest()),
                term_head: None,
                counter_loop_head: Some(prepared.entry_shape()),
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
            dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerAbi20,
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
        let BeamSourceIdentity::RawBeam(source) =
            callable.module().module().metadata.source_identity
        else {
            return false;
        };
        let mut state = lock(&self.inner.state);
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        // A complete canonical preparation found no definition in this exact
        // generation. Other heads cannot make that immutable source eligible.
        let start = state
            .cold_entries
            .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source < source));
        let end = start
            + state.cold_entries[start..]
                .partition_point(|slot| slot.as_ref().is_some_and(|row| row.source == source));
        if state.cold_entries[start..end].iter().flatten().any(|row| {
            product == dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerAbi20
                && row.product() == product
                && matches!(row.policy, ColdEntryPolicy::NoDefinitions)
                && row.generation.matches(callable)
        }) {
            return false;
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
                #[cfg(feature = "scoped-term-control-jit")]
                let source_slot = match product {
                    dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerAbi20 => {
                        state.find_entry(source)
                    }
                    dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30 => {
                        state.find_term_head(source, entry_ip, arity)
                    }
                    dreamvm_native_code::NativeExecutionProduct::
                        ScopedTermControlCounterLoopAbi31 =>
                    {
                        state.find_counter_loop_head(source, entry_ip, arity)
                    }
                    dreamvm_native_code::NativeExecutionProduct::LegacyOwningAbi12 => None,
                };
                #[cfg(not(feature = "scoped-term-control-jit"))]
                let source_slot = state.find_entry(source);
                source_slot.map(|slot| matches!(state.entry(slot).state, EntryState::Owned { .. }))
            } else {
                None
            };
            let row = state.cold_entries[index]
                .as_mut()
                .expect("matched cold row remains present");
            match row.policy {
                ColdEntryPolicy::InterpreterOnly | ColdEntryPolicy::NoDefinitions => {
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
        let live = state.reclaim_expired_cold_entries();
        if live == state.cold_entries.len() {
            return false;
        }
        let insertion =
            cold_product_range(&state.cold_entries, source, entry_ip, arity, product).end;
        state.cold_entries[insertion..=live].rotate_right(1);
        state.cold_entries[insertion] = Some(ColdEntryObservation {
            #[cfg(feature = "scoped-term-control-jit")]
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
            dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerAbi20,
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
        let policy = match request {
            NativeTextRequest::Owned => ColdEntryPolicy::InterpreterOnly,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions) => {
                ColdEntryPolicy::NoDefinitions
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
            && !matches!(
                row.policy,
                ColdEntryPolicy::InterpreterOnly | ColdEntryPolicy::NoDefinitions
            )
        {
            row.policy = policy;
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
        if state.lifecycle != ServiceLifecycle::Open {
            return false;
        }
        let Some(index) = state.find_entry(source) else {
            return false;
        };
        let EntryState::Owned { product, .. } = &state.entry(index).state else {
            return false;
        };
        let Some(StoredArtifact::Production(artifact)) = &product.artifact else {
            return false;
        };
        if artifact.integer_packet().is_none() {
            return false;
        }
        let Some(text) = artifact.text.as_ref() else {
            return false;
        };
        let Some(head) = module.function_at_ip(entry_ip) else {
            return false;
        };
        if head.arity != arity || module.label_offsets.get(&head.entry) != Some(&entry_ip) {
            return false;
        }
        let identity = dreamvm_native_code::NativeFunctionIdentity::new(
            head.entry.0,
            dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerEntry,
        );
        text.integer_entry_bytes(identity).is_some()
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
        self.bind_callable_head_with(code_server, callable, head, None)
    }

    #[cfg(feature = "scoped-term-control-jit")]
    fn bind_counter_loop_callable_head(
        &self,
        code_server: &mut dreamvm_code_server::CodeServer,
        callable: &dreamvm_code_server::CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        expected_key: ArtifactKeyDigest,
    ) -> Result<CodeBindingLease, SelectedBindingError> {
        self.bind_callable_head_with(
            code_server,
            callable,
            Some((entry_ip, arity)),
            Some(expected_key),
        )
    }

    fn bind_callable_head_with(
        &self,
        code_server: &mut dreamvm_code_server::CodeServer,
        callable: &dreamvm_code_server::CallableGenerationLease,
        head: Option<(usize, u32)>,
        counter_loop_key: Option<ArtifactKeyDigest>,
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
            #[cfg(feature = "scoped-term-control-jit")]
            let index = if let Some(canonical) = counter_loop_key {
                let (entry_ip, arity) = head.ok_or(Error::Unavailable)?;
                state
                    .find_identity(AdmissionIdentity {
                        source,
                        canonical: Some(canonical),
                        term_head: None,
                        counter_loop_head: Some((entry_ip, arity)),
                    })
                    .ok_or(Error::Unavailable)?
            } else {
                head.and_then(|(ip, arity)| state.find_term_head(source, ip, arity))
                    .or_else(|| state.find_entry(source))
                    .ok_or(Error::Unavailable)?
            };
            #[cfg(not(feature = "scoped-term-control-jit"))]
            let index = {
                let _ = head;
                let _ = counter_loop_key;
                state.find_entry(source).ok_or(Error::Unavailable)?
            };
            let identity = state.entry(index).identity;
            let artifact = match &state.entry(index).state {
                EntryState::Owned { product, .. } => match &product.artifact {
                    Some(StoredArtifact::Production(artifact)) => Arc::clone(artifact),
                    _ => return Err(Error::Unavailable),
                },
                EntryState::Building { .. } => return Err(Error::Unavailable),
            };
            #[cfg(feature = "scoped-term-control-jit")]
            if counter_loop_key.is_some() && artifact.counter_loop_packet().is_none() {
                return Err(Error::Unavailable);
            }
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
            let slot = state
                .bindings
                .iter()
                .position(|slot| matches!(slot, BindingSlot::Free))
                .ok_or(Error::Capacity)?;
            let owner_bytes = if generation.is_some() {
                0
            } else {
                u64::try_from(size_of::<GenerationBindingOwner>()).map_err(|_| Error::Capacity)?
            };
            let view_bytes =
                u64::try_from(size_of::<SelectedBinding>()).map_err(|_| Error::Capacity)?;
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
            Ok(prepared) => return Ok(Some(prepared)),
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
                SelectedPacket::Integer(statepoints),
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
            )
        }
        #[cfg(feature = "scoped-term-control-jit")]
        WorkerBuild::CounterLoopProduction { source, prepared } => {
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
                SelectedPacket::CounterLoop(emitted.packet),
            )
        }
        #[cfg(test)]
        WorkerBuild::Test(build) => {
            let inner = inner.upgrade().ok_or(NativeTextTerminal::StoreClosed)?;
            build.run(_source, inner.product_accounting.clone())
        }
    }
}

fn finish_selected_product(
    inner: &Arc<ServiceInner>,
    source: RawBeamSha256,
    key: &dreamvm_native_code::PersistentArtifactKey,
    artifact: crate::StaticModuleArtifact,
    packet: SelectedPacket,
) -> Result<(BuildProduct, bool), NativeTextTerminal> {
    let artifact = load_static_module_artifact_for_store(artifact, &inner.accounting)
        .map_err(|_| NativeTextTerminal::BackendRejected)?;
    if text_artifact_digest(&artifact) != key.digest() {
        return Err(NativeTextTerminal::BackendRejected);
    }
    #[cfg(feature = "scoped-term-control-jit")]
    if let SelectedPacket::CounterLoop(packet) = &packet
        && artifact.qualified_counter_loop_entry(packet).is_none()
    {
        return Err(NativeTextTerminal::BackendRejected);
    }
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
        .ok_or(NativeTextTerminal::ActualExceedsDeclaration)?;
    inner.product_accounting.record_creation(actual);
    let owner = Arc::new(SelectedArtifactOwner {
        text: Some(artifact),
        packet: Some(packet),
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

#[cfg(test)]
mod tests {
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
        execution_word_invocation::observation::begin(source, capacity);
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
                    let expected = (0..n)
                        .fold((0i64, 1i64), |(previous, next), _| (next, previous + next))
                        .0;
                    assert_eq!(actual, expected);
                    return execution_word_invocation::observation::snapshot();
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
    fn real_scheduler_fib_native_yield_resume() {
        let counts = real_scheduler_fib_native(18, 256);
        assert!(counts.calls > 0, "actual generated calls: {counts:?}");
        assert!(counts.exits[0] > 0, "actual generated return: {counts:?}");
        assert!(counts.exits[1] > 0, "actual generated yield: {counts:?}");
        assert!(
            counts.resumes > 0,
            "original continuation resumed: {counts:?}"
        );
        assert_eq!(
            counts.scoped_resumes, counts.resumes,
            "retained fib resumes use the original active quantum: {counts:?}"
        );
        assert_eq!(counts.exits[4], 0, "no invalid generated refusal");
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn real_scheduler_fib_native_parent_capacity_deopt() {
        let counts = real_scheduler_fib_native(12, 1);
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
    fn real_scheduler_external_scalar_leaf_preserves_normal_tail_and_deopt() {
        use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
        let big = |value: i64| {
            erly_etf::Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: (value as u64).to_le_bytes().to_vec(),
            })
        };
        for (caller_name, function_name, args, expected, overflow) in [
            (
                "jit_callext_a",
                "run",
                vec![erly_etf::Term::Integer(2), erly_etf::Term::Integer(0)],
                Some(erly_etf::Term::SmallInteger(3)),
                false,
            ),
            (
                "jit_callext_native_a",
                "hot",
                vec![erly_etf::Term::Integer(7)],
                Some(erly_etf::Term::SmallInteger(17)),
                false,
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
                false,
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
            let (construction, provider) =
                execution_word_invocation::build_selected((*plan).clone());
            let service = provider.upgrade().expect("original service owner");
            let waiter =
                pending(service.request_module(&callee, &bifs, declaration(plan.limits())));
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
                            assert!(counts.calls > 0, "actual leaf invocation: {counts:?}");
                            assert!(counts.exits[0] > 0, "actual leaf Return: {counts:?}");
                            assert_eq!(counts.exits[4], 0, "no invalid generated refusal");
                            if overflow {
                                assert!(counts.exits[3] > 0, "actual overflow deopt: {counts:?}");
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
                        let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error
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
    fn assert_counter_loop_head_binding(include_integer_entry: bool) {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("subsys_counters", &bifs);
        let head = module
            .functions
            .iter()
            .find(|head| {
                module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|atom| atom.as_str() == "add_loop")
            })
            .expect("real counter-loop fixture head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("counter-loop head has an exact entry IP");
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => panic!("real counter-loop fixture source"),
        };
        let mut harness = real_binding_harness(&plan);
        let service = harness
            .provider
            .upgrade()
            .expect("original lifecycle retains the selected service");

        if include_integer_entry {
            let waiter = pending(service.submit(
                source,
                declaration(plan.limits()),
                WorkerBuild::Test(TestBuild::Complete {
                    actual: actual(),
                    drops: Arc::new(AtomicUsize::new(0)),
                    panic_before_insert: false,
                }),
            ));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
        }

        let waiter = pending(service.request_counter_loop_head(
            &module,
            entry_ip,
            head.arity,
            &bifs,
            declaration(plan.limits()),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        let counter_identity = {
            let state = lock(&service.inner.state);
            let counter_identity = state
                .entries
                .iter()
                .flatten()
                .find(|entry| {
                    entry.identity.source == source
                        && entry.identity.counter_loop_head == Some((entry_ip, head.arity))
                })
                .map(|entry| entry.identity)
                .expect("ABI 3.1 head retains its exact source identity");
            assert!(matches!(
                &state
                    .entry(
                        state
                            .find_identity(counter_identity)
                            .expect("indexed ABI 3.1 row")
                    )
                    .state,
                EntryState::Owned { .. }
            ));
            assert_eq!(
                state.find_entry(source).is_some(),
                include_integer_entry,
                "the ordinary integer identity remains independent"
            );
            counter_identity
        };

        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let module_name = module.module_name().clone();
        let callable = harness
            .server
            .admit_current_module(&module_name)
            .expect("ordinary exact-generation callable admission");
        let binding = service
            .bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip,
                head.arity,
                counter_identity
                    .canonical
                    .expect("ABI 3.1 identity has a canonical product key"),
            )
            .expect("ABI 3.1 lookup selects its own source head");
        assert!(binding.matches_activation(&callable));
        assert!(
            binding
                .binding
                .artifact
                .as_ref()
                .and_then(|artifact| artifact.counter_loop_packet())
                .is_some(),
            "the selected generation binding retains the ABI 3.1 packet"
        );
        assert!(matches!(
            service.bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip.saturating_add(1),
                head.arity,
                counter_identity
                    .canonical
                    .expect("ABI 3.1 identity has a canonical product key"),
            ),
            Err(SelectedBindingError::Unavailable)
        ));

        drop(binding);
        drop(callable);
        harness.owner.begin_close();
        await_closed(&service);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn abi31_counter_loop_binding_selects_its_head_beside_integer_identity() {
        assert_counter_loop_head_binding(true);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn abi31_counter_loop_binding_selects_its_head_without_integer_identity() {
        assert_counter_loop_head_binding(false);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    struct CounterLoopFixture {
        scheduler: dreamvm_sched::Scheduler,
        activated: Arc<dreamvm_code_server::ActivatedExecutionModule>,
        add_loop_entry: dreamvm_term::AtomIndex,
        run: dreamvm_term::AtomIndex,
        service: Weak<NativeCodeService>,
        source: RawBeamSha256,
        counter_entry_ip: usize,
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn real_scheduler_counter_loop_fixture() -> CounterLoopFixture {
        real_scheduler_counter_loop_fixture_with_test_executor(true)
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn real_scheduler_counter_loop_production_fixture() -> CounterLoopFixture {
        real_scheduler_counter_loop_fixture_with_test_executor(false)
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn real_scheduler_counter_loop_fixture_with_test_executor(
        use_counter_loop_test_executor: bool,
    ) -> CounterLoopFixture {
        use dreamvm_sched::Scheduler;

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let (construction, provider) = if use_counter_loop_test_executor {
            execution_word_invocation::build_selected_counter_loop_test((*plan).clone())
        } else {
            execution_word_invocation::build_selected((*plan).clone())
        };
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
        let (module, erlang, lists, source, counter_entry_ip) = {
            let environment = scheduler.arc_environment();
            let bifs = environment.bifs.bif_table.as_ref();
            let module = lowered_fixture_module("subsys_counters", bifs);
            let source = match module.metadata.source_identity {
                BeamSourceIdentity::RawBeam(source) => source,
                BeamSourceIdentity::Synthetic => panic!("fixture has raw source identity"),
            };
            let head = module
                .functions
                .iter()
                .find(|head| {
                    module
                        .atom_image
                        .get(head.name)
                        .is_some_and(|atom| atom.as_str() == "add_loop")
                        && head.arity == 2
                })
                .expect("real counter-loop fixture head");
            let counter_entry_ip = *module
                .label_offsets
                .get(&head.entry)
                .expect("counter-loop head has an exact entry IP");
            if use_counter_loop_test_executor {
                let service = provider
                    .upgrade()
                    .expect("scheduler retains the original native-code owner");
                let waiter = pending(service.request_counter_loop_head(
                    &module,
                    counter_entry_ip,
                    head.arity,
                    bifs,
                    declaration(plan.limits()),
                ));
                assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
                drop(waiter);
            }

            let erlang_bytes = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
                .expect("pinned OTP erlang module is committed");
            let erlang_repr = parse_beam(erlang_bytes).expect("parse pinned OTP erlang module");
            let erlang = Arc::new(lower(&erlang_repr, bifs).expect("lower pinned OTP erlang"));
            let lists_bytes = dreamvm_test_fixtures::otp_fixture_bytes("lists")
                .expect("pinned OTP lists module is committed");
            let lists_repr = parse_beam(lists_bytes).expect("parse pinned OTP lists module");
            let lists = Arc::new(lower(&lists_repr, bifs).expect("lower pinned OTP lists"));
            (module, erlang, lists, source, counter_entry_ip)
        };
        scheduler
            .activate_portable_module(erlang)
            .expect("activate the real erlang:spawn_link/1 wrapper");
        scheduler
            .activate_portable_module(lists)
            .expect("activate the real lists:seq/2 implementation");
        let activated = scheduler
            .activate_portable_module(module)
            .expect("original joined callable publication");
        let add_loop_entry = scheduler
            .atom_table()
            .intern("add_loop_entry")
            .expect("fixture counter-loop wrapper atom");
        let run = scheduler
            .atom_table()
            .intern("run")
            .expect("fixture run atom");
        CounterLoopFixture {
            scheduler,
            activated,
            add_loop_entry,
            run,
            service: provider,
            source,
            counter_entry_ip,
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[derive(Debug)]
    enum CounterLoopTestTerminal {
        ExitedNormally(erly_etf::Term),
        ExitedAbnormally(erly_etf::Term),
        Exception(dreamvm_error::Class, erly_etf::Term),
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn run_counter_loop_entry(
        fixture: &mut CounterLoopFixture,
        function: dreamvm_term::AtomIndex,
        args: &[erly_etf::Term],
    ) -> CounterLoopTestTerminal {
        use dreamvm_sched::{RunResult, SchedulerExitReason};

        let entry = fixture
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("original direct entry");
        let pid = fixture
            .scheduler
            .try_spawn_activated_boot_driver(Arc::clone(&fixture.activated), entry)
            .expect("original CLI boot-driver entry");
        for _ in 0..50_000 {
            match fixture.scheduler.run_one() {
                RunResult::Exited(owner, reason, value) if owner == pid => {
                    match reason {
                        SchedulerExitReason::Abnormal(reason) => {
                            return CounterLoopTestTerminal::ExitedAbnormally(
                                dreamvm_etf::owned_to_etf(reason)
                                    .expect("abnormal reason projects to ETF"),
                            );
                        }
                        SchedulerExitReason::Normal => {}
                    }
                    return CounterLoopTestTerminal::ExitedNormally(
                        dreamvm_etf::owned_to_etf(value).expect("original selected result"),
                    );
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error
                    else {
                        panic!("original owned exception: {error:?}")
                    };
                    let (class, _, reason, _) = exception.into_parts();
                    return CounterLoopTestTerminal::Exception(
                        class,
                        dreamvm_etf::owned_to_etf(reason)
                            .expect("original exception reason projects to ETF"),
                    );
                }
                _ => {}
            }
        }
        panic!("real counter-loop fixture did not finish within its scheduler bound");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn counter_loop_product_state(fixture: &CounterLoopFixture) -> Result<(), String> {
        let Some(service) = fixture.service.upgrade() else {
            return Err("native-code service dropped".to_owned());
        };
        let state = lock(&service.inner.state);
        let cold_row = state.cold_entries[cold_product_range(
            &state.cold_entries,
            fixture.source,
            fixture.counter_entry_ip,
            2,
            dreamvm_native_code::NativeExecutionProduct::ScopedTermControlCounterLoopAbi31,
        )]
        .iter()
        .flatten()
        .next()
        .map(|row| {
            let policy = match row.policy {
                ColdEntryPolicy::Observing => "Observing",
                ColdEntryPolicy::Pending => "Pending",
                ColdEntryPolicy::InterpreterOnly => "InterpreterOnly",
                ColdEntryPolicy::NoDefinitions => "NoDefinitions",
            };
            format!("{policy}/{}", row.count)
        })
        .unwrap_or_else(|| "absent".to_owned());
        let Some(index) = state.find_counter_loop_head(fixture.source, fixture.counter_entry_ip, 2)
        else {
            return Err(format!("ABI31 admission absent; cold={cold_row}"));
        };
        match &state.entry(index).state {
            EntryState::Building { .. } => Err(format!("ABI31 build pending; cold={cold_row}")),
            EntryState::Owned { product, .. } => {
                let ready = product
                    .artifact
                    .as_ref()
                    .is_some_and(|artifact| match artifact {
                        StoredArtifact::Production(artifact) => {
                            artifact.counter_loop_packet().is_some()
                        }
                        #[cfg(test)]
                        StoredArtifact::Test(_) => false,
                    });
                if ready {
                    Ok(())
                } else {
                    Err(format!("ABI31 packet unavailable; cold={cold_row}"))
                }
            }
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    fn wait_for_counter_loop_product(fixture: &CounterLoopFixture) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match counter_loop_product_state(fixture) {
                Ok(()) => return,
                Err(state) => assert!(
                    std::time::Instant::now() < deadline,
                    "normal Executor did not finish its naturally submitted ABI31 build: {state}"
                ),
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_counter_loop_generated_invocation() {
        let mut fixture = real_scheduler_counter_loop_fixture();

        execution_word_invocation::reset_counter_loop_test_observation();
        crate::execution_word_lowering::counter_loop_invocation::
            reset_generated_counter_loop_entries();
        let run = fixture.run.clone();
        let result = run_counter_loop_entry(
            &mut fixture,
            run,
            &[
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::SmallInteger(7),
            ],
        );
        let CounterLoopTestTerminal::ExitedNormally(actual) = result else {
            panic!("real generated counter fixture did not return normally");
        };
        assert_eq!(
            actual,
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::SmallInteger(7),
                erly_etf::Term::SmallInteger(7),
            ])
        );
        let admission = execution_word_invocation::counter_loop_test_observation();
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::generated_counter_loop_entries(
            ) > 0,
            "the scheduler entered the sealed generated ABI 3.1 graph; admission {admission:?}"
        );
        assert_eq!(
            crate::execution_word_lowering::counter_loop_invocation::committed_counter_loop_calls(),
            7,
            "all fixture counter updates commit in the generated graph"
        );
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::
                completed_counter_loop_backedges()
                > 0,
            "the generated graph completes a native loop backedge"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_counter_loop_production_executor_selects_generated_region() {
        let mut fixture = real_scheduler_counter_loop_production_fixture();
        const UPDATES: i32 = 512;
        execution_word_invocation::reset_counter_loop_test_observation();
        crate::execution_word_lowering::counter_loop_invocation::
            reset_generated_counter_loop_entries();

        let run = fixture.run.clone();
        let result = run_counter_loop_entry(
            &mut fixture,
            run,
            &[
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::Integer(UPDATES),
            ],
        );
        assert!(matches!(
            &result,
            CounterLoopTestTerminal::ExitedNormally(erly_etf::Term::Tuple(fields))
                if fields == &vec![
                    erly_etf::Term::SmallInteger(1),
                    erly_etf::Term::Integer(UPDATES),
                    erly_etf::Term::Integer(UPDATES),
                ]
        ));
        wait_for_counter_loop_product(&fixture);
        execution_word_invocation::reset_counter_loop_test_observation();
        crate::execution_word_lowering::counter_loop_invocation::
            reset_generated_counter_loop_entries();
        const WARM_UPDATES: i32 = 7;
        let run = fixture.run.clone();
        let result = run_counter_loop_entry(
            &mut fixture,
            run,
            &[
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::SmallInteger(WARM_UPDATES as u8),
            ],
        );
        assert!(matches!(
            &result,
            CounterLoopTestTerminal::ExitedNormally(erly_etf::Term::Tuple(fields))
                if fields == &vec![
                    erly_etf::Term::SmallInteger(1),
                    erly_etf::Term::SmallInteger(WARM_UPDATES as u8),
                    erly_etf::Term::SmallInteger(WARM_UPDATES as u8),
                ]
        ));
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::generated_counter_loop_entries(
            ) > 0,
            "the production Executor nominates and enters the exact ABI 3.1 artifact"
        );
        assert_eq!(
            crate::execution_word_lowering::counter_loop_invocation::committed_counter_loop_calls(),
            u64::try_from(WARM_UPDATES).expect("positive fixture update count"),
            "the warm production route commits every counter update in generated execution"
        );
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::
                completed_counter_loop_backedges()
                > 0,
            "the production route completes a generated native backedge"
        );
        assert_eq!(
            execution_word_invocation::counter_loop_test_observation().native_returns,
            1,
            "the warm production route returns through the generated source guard"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_counter_loop_zero_and_unsupported_counts_fall_back_before_bif() {
        let mut fixture = real_scheduler_counter_loop_fixture();
        let invalid_reference = erly_etf::Term::SmallInteger(17);
        let below_fixnum_min = erly_etf::Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: (dreamvm_term::fixnum::FIXNUM_MIN - 1)
                .unsigned_abs()
                .to_le_bytes()
                .to_vec(),
        });
        let cases = [
            ("negative", erly_etf::Term::Integer(-1)),
            (
                "fixnum minimum",
                erly_etf::Term::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Negative,
                    digits: dreamvm_term::fixnum::FIXNUM_MIN
                        .unsigned_abs()
                        .to_le_bytes()
                        .to_vec(),
                }),
            ),
            ("outside small-integer range", below_fixnum_min),
        ];

        execution_word_invocation::reset_counter_loop_test_observation();
        crate::execution_word_lowering::counter_loop_invocation::
            reset_generated_counter_loop_entries();
        let add_loop_entry = fixture.add_loop_entry.clone();
        let zero = run_counter_loop_entry(
            &mut fixture,
            add_loop_entry,
            &[invalid_reference.clone(), erly_etf::Term::SmallInteger(0)],
        );
        assert!(matches!(
            &zero,
            CounterLoopTestTerminal::ExitedNormally(erly_etf::Term::Atom(atom))
                if atom.as_str() == "ok"
        ));
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::generated_counter_loop_entries(
            ) > 0,
            "zero reaches the generated source guard"
        );
        assert_eq!(
            crate::execution_word_lowering::counter_loop_invocation::counter_loop_call_attempts(),
            0,
            "the zero clause does not read or call with its invalid reference"
        );
        assert_eq!(
            execution_word_invocation::counter_loop_test_observation().native_returns,
            1,
            "zero executes the generated source guard and returns before the BIF"
        );

        for (name, count) in cases {
            execution_word_invocation::reset_counter_loop_test_observation();
            crate::execution_word_lowering::counter_loop_invocation::
                reset_generated_counter_loop_entries();
            let add_loop_entry = fixture.add_loop_entry.clone();
            let result = run_counter_loop_entry(
                &mut fixture,
                add_loop_entry,
                &[invalid_reference.clone(), count],
            );
            assert!(
                matches!(
                    &result,
                    CounterLoopTestTerminal::Exception(
                        dreamvm_error::Class::Error,
                        erly_etf::Term::Atom(atom),
                    ) if atom.as_str() == "badarg"
                ),
                "ordinary bytecode preserves the badarg for {name}: {result:?}"
            );
            assert!(
                crate::execution_word_lowering::counter_loop_invocation::
                    generated_counter_loop_entries()
                    > 0,
                "{name} is checked by the selected generated entry"
            );
            assert_eq!(
                crate::execution_word_lowering::counter_loop_invocation::counter_loop_call_attempts(
                ),
                0,
                "{name} falls back before invoking counters:add/3"
            );
            assert_eq!(
                crate::execution_word_lowering::counter_loop_invocation::
                    committed_counter_loop_calls(),
                0,
                "{name} has no generated counter effect"
            );
        }

        execution_word_invocation::reset_counter_loop_test_observation();
        crate::execution_word_lowering::counter_loop_invocation::
            reset_generated_counter_loop_entries();
        let add_loop_entry = fixture.add_loop_entry.clone();
        let result = run_counter_loop_entry(
            &mut fixture,
            add_loop_entry,
            &[invalid_reference, erly_etf::Term::SmallInteger(1)],
        );
        assert!(
            matches!(
                &result,
                CounterLoopTestTerminal::Exception(
                    dreamvm_error::Class::Error,
                    erly_etf::Term::Atom(atom),
                ) if atom.as_str() == "badarg"
            ),
            "a selected callback error retains the Error class and badarg reason: {result:?}"
        );
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::generated_counter_loop_entries(
            ) > 0,
            "positive count enters the generated graph before the callback error"
        );
        assert_eq!(
            crate::execution_word_lowering::counter_loop_invocation::counter_loop_call_attempts(),
            1,
            "the selected counters:add/3 callback is invoked once"
        );
        assert_eq!(
            crate::execution_word_lowering::counter_loop_invocation::committed_counter_loop_calls(),
            0,
            "invalid reference fails before a counter update commits"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn real_scheduler_counter_loop_after_effect_yield_does_not_replay_update() {
        let mut fixture = real_scheduler_counter_loop_fixture();
        const UPDATES: i64 = 5_000;
        execution_word_invocation::reset_counter_loop_test_observation();
        crate::execution_word_lowering::counter_loop_invocation::
            reset_generated_counter_loop_entries();

        let run = fixture.run.clone();
        let result = run_counter_loop_entry(
            &mut fixture,
            run,
            &[
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::Integer(UPDATES as i32),
            ],
        );
        assert!(matches!(
            &result,
            CounterLoopTestTerminal::ExitedNormally(erly_etf::Term::Tuple(fields))
                if fields == &vec![
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::Integer(UPDATES as i32),
                erly_etf::Term::Integer(UPDATES as i32),
            ]
        ));

        let admission = execution_word_invocation::counter_loop_test_observation();
        assert!(
            admission.after_effect_yields > 0,
            "the generated call crossed a real post-effect reduction boundary: {admission:?}"
        );
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::committed_counter_loop_calls()
                > 0,
            "the selected callback committed in generated code"
        );
        assert!(
            crate::execution_word_lowering::counter_loop_invocation::
                completed_counter_loop_backedges()
                > 0,
            "the emitted loop completed a native backedge"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[cfg(feature = "scoped-term-control-jit")]
    #[test]
    fn abi31_counter_loop_binding_selects_exact_key_for_duplicate_source_head() {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut alternate_bifs = BifTable::with_capabilities(&["clock"]);
        alternate_bifs.extend_process_bif_resolver();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("subsys_counters", &bifs);
        let head = module
            .functions
            .iter()
            .find(|head| {
                module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|atom| atom.as_str() == "add_loop")
            })
            .expect("real counter-loop fixture head");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("counter-loop head has an exact entry IP");
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => panic!("real counter-loop fixture source"),
        };
        let mut harness = real_binding_harness(&plan);
        let service = harness
            .provider
            .upgrade()
            .expect("original lifecycle retains the selected service");

        for table in [&bifs, &alternate_bifs] {
            let waiter = pending(service.request_counter_loop_head(
                &module,
                entry_ip,
                head.arity,
                table,
                declaration(plan.limits()),
            ));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
        }

        let selections = {
            let state = lock(&service.inner.state);
            let selections: Vec<_> = state
                .entries
                .iter()
                .flatten()
                .filter(|entry| {
                    entry.identity.source == source
                        && entry.identity.counter_loop_head == Some((entry_ip, head.arity))
                })
                .map(|entry| {
                    let EntryState::Owned { product, .. } = &entry.state else {
                        panic!("both exact ABI 3.1 products are owned");
                    };
                    let Some(StoredArtifact::Production(artifact)) = product.artifact.as_ref()
                    else {
                        panic!("ABI 3.1 product retains its production owner");
                    };
                    let packet = artifact
                        .counter_loop_packet()
                        .expect("ABI 3.1 product retains its exact packet");
                    (entry.identity, packet.commitment)
                })
                .collect();
            assert_eq!(selections.len(), 2, "both canonical BIF identities coexist");
            assert_ne!(
                selections[0].0.canonical, selections[1].0.canonical,
                "different loaded BIF tables produce distinct artifact keys"
            );
            assert_ne!(
                selections[0].1, selections[1].1,
                "the retained packet commitment includes its selected BIF table"
            );
            selections
        };

        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let module_name = module.module_name().clone();
        let callable = harness
            .server
            .admit_current_module(&module_name)
            .expect("ordinary exact-generation callable admission");
        // One native generation owner retains the sole grant while distinct
        // exact artifact views select their own keys and packets.
        let mut selections = selections.into_iter();
        let (first_identity, first_commitment) =
            selections.next().expect("first source-head product");
        let (second_identity, second_commitment) =
            selections.next().expect("second source-head product");
        let first_key = first_identity
            .canonical
            .expect("first ABI 3.1 identity has its canonical artifact key");
        let second_key = second_identity
            .canonical
            .expect("second ABI 3.1 identity has its canonical artifact key");
        let first = service
            .bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip,
                head.arity,
                first_key,
            )
            .expect("first exact canonical identity selects its ABI 3.1 product");
        let mut foreign = real_binding_harness(&plan);
        let before_foreign_view = service.snapshot();
        assert!(matches!(
            service.bind_counter_loop_callable_head(
                &mut foreign.server,
                &callable,
                entry_ip,
                head.arity,
                second_key,
            ),
            Err(SelectedBindingError::Generation(
                dreamvm_code_server::NativeGenerationBindingRejection::ForeignService
            ))
        ));
        let after_foreign_view = service.snapshot();
        assert_eq!(
            after_foreign_view.reservation,
            before_foreign_view.reservation
        );
        assert_eq!(
            after_foreign_view.product_accounting,
            before_foreign_view.product_accounting
        );
        let second = service
            .bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip,
                head.arity,
                second_key,
            )
            .expect("second exact canonical identity adds a view to the generation owner");
        assert!(first.matches_activation(&callable));
        assert!(second.matches_activation(&callable));
        assert!(!Arc::ptr_eq(&first.binding, &second.binding));
        assert!(
            Arc::ptr_eq(
                first.binding.generation.as_ref().unwrap(),
                second.binding.generation.as_ref().unwrap()
            ),
            "exact artifacts share one generation owner"
        );
        let first_artifact = first
            .binding
            .artifact
            .as_ref()
            .expect("first binding retains its selected artifact owner");
        assert_eq!(
            text_artifact_digest(first_artifact.text.as_deref().expect("selected text")),
            first_key,
            "first view resolves through its exact canonical product identity"
        );
        assert_eq!(
            first_artifact
                .counter_loop_packet()
                .expect("first exact ABI 3.1 packet")
                .commitment,
            first_commitment
        );
        let second_artifact = second
            .binding
            .artifact
            .as_ref()
            .expect("second binding retains its selected artifact owner");
        assert_eq!(
            text_artifact_digest(second_artifact.text.as_deref().expect("selected text")),
            second_key,
            "second view resolves through its exact canonical product identity"
        );
        assert_eq!(
            second_artifact
                .counter_loop_packet()
                .expect("second exact ABI 3.1 packet")
                .commitment,
            second_commitment
        );
        let before_repeat = service.snapshot();
        let owned_slots_before_repeat = lock(&service.inner.state)
            .bindings
            .iter()
            .filter(|slot| matches!(slot, BindingSlot::Owned(_)))
            .count();
        let repeated_second = service
            .bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip,
                head.arity,
                second_key,
            )
            .expect("repeating artifact B reuses its exact view after artifact A");
        assert!(Arc::ptr_eq(&second.binding, &repeated_second.binding));
        let after_repeat = service.snapshot();
        let owned_slots_after_repeat = lock(&service.inner.state)
            .bindings
            .iter()
            .filter(|slot| matches!(slot, BindingSlot::Owned(_)))
            .count();
        assert_eq!(owned_slots_after_repeat, owned_slots_before_repeat);
        assert_eq!(after_repeat.reservation, before_repeat.reservation);
        assert_eq!(
            after_repeat.product_accounting,
            before_repeat.product_accounting
        );
        let attached = service.snapshot().product_accounting;
        assert_eq!(
            attached.generation_owner_metadata_bytes_created,
            u64::try_from(size_of::<GenerationBindingOwner>()).unwrap(),
            "the two artifact views consume one generation-owner admission"
        );
        assert_eq!(
            attached.binding_view_metadata_bytes_created,
            2 * u64::try_from(size_of::<SelectedBinding>()).unwrap(),
            "each exact artifact view reserves separate metadata"
        );
        assert_eq!(
            harness
                .server
                .prepare_native_generation_binding(
                    &callable,
                    service._pairing.as_ref().unwrap().prepare_generation_join(),
                )
                .unwrap_err()
                .reason,
            dreamvm_code_server::NativeGenerationBindingRejection::AlreadyIssued,
            "the second artifact view does not consume another generation grant"
        );
        drop(first);
        drop(second);
        drop(repeated_second);
        let mut mismatched_digest = *first_key.as_bytes();
        mismatched_digest[0] ^= 0x80;
        assert!(matches!(
            service.bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip,
                head.arity,
                ArtifactKeyDigest::new(mismatched_digest),
            ),
            Err(SelectedBindingError::Unavailable)
        ));
        assert!(matches!(
            service.bind_counter_loop_callable_head(
                &mut harness.server,
                &callable,
                entry_ip.saturating_add(1),
                head.arity,
                first_key,
            ),
            Err(SelectedBindingError::Unavailable)
        ));

        drop(callable);
        harness.owner.begin_close();
        await_closed(&service);
        let released = service.snapshot().product_accounting;
        assert_eq!(
            released.generation_owner_metadata_bytes_created,
            released.generation_owner_metadata_bytes_released
        );
        assert_eq!(
            released.binding_view_metadata_bytes_created,
            released.binding_view_metadata_bytes_released
        );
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
                        let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error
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
            let waiter =
                pending(service.request_module(&callee, &bifs, declaration(plan.limits())));
            assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
            drop(waiter);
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
                            assert!(counts.calls > 0, "actual leaf invocation: {counts:?}");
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
                        assert!(expected.is_none(), "external caller raised {error:?}");
                        let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error
                        else {
                            panic!("ordinary callee has an owned exception terminal: {error:?}");
                        };
                        let (_, _, reason, stacktrace) = exception.into_parts();
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).expect("original exception reason"),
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
                assert!(
                    binding_witnesses.is_empty(),
                    "non-Small entry must decline before binding"
                );
                let counts = execution_word_invocation::observation::snapshot();
                assert_eq!(
                    counts.calls, 0,
                    "non-Small entry must decline before invocation"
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
        for name in ["otp/erlang", "otp/erts_internal"] {
            let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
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
        for name in ["otp/erlang", "otp/erts_internal"] {
            let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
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
        for name in ["otp/erlang", "otp/erts_internal"] {
            let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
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

    #[cfg(feature = "execution-word-jit")]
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
        assert!(!service.observe_cold_integer_entry(&replacement, entry, 1));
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
        assert!(!service.observe_cold_integer_entry(&fresh, entry, 1));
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

    #[cfg(feature = "execution-word-jit")]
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
    fn cold_term_no_definitions_only_suppresses_its_exact_head() {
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

        for _ in 0..7 {
            assert!(!service.observe_cold_product_entry(&callable, unsupported, 2, product,));
        }
        assert!(service.observe_cold_product_entry(&callable, unsupported, 2, product,));
        let request =
            service.request_term_head(&module, unsupported, 2, &bifs, declaration(plan.limits()));
        assert!(matches!(
            &request,
            NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
        ));
        service.observe_cold_product_result(&callable, unsupported, 2, &request, product);

        for _ in 0..7 {
            assert!(!service.observe_cold_product_entry(&callable, supported, 2, product,));
        }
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
        let abi30 = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;
        let abi31 = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlCounterLoopAbi31;

        for (product, request) in [
            (
                abi30,
                service.request_term_head(&module, entry_ip, 2, &bifs, declaration(plan.limits())),
            ),
            (
                abi31,
                service.request_counter_loop_head(
                    &module,
                    entry_ip,
                    2,
                    &bifs,
                    declaration(plan.limits()),
                ),
            ),
        ] {
            assert!(matches!(
                &request,
                NativeTextRequest::Bypass(NativeTextTerminal::NoDefinitions)
            ));
            for _ in 0..7 {
                assert!(!service.observe_cold_product_entry(&callable, entry_ip, 2, product));
            }
            assert!(service.observe_cold_product_entry(&callable, entry_ip, 2, product));
            service.observe_cold_product_result(&callable, entry_ip, 2, &request, product);
        }

        reset_term_control_head_directory_lookups();
        for _ in 0..8 {
            assert!(!service.selected_term_control_entry_ready(&callable, entry_ip, 2));
            assert!(!service.observe_cold_product_entry(&callable, entry_ip, 2, abi30));
            assert!(!service.observe_cold_product_entry(&callable, entry_ip, 2, abi31));
        }
        assert_eq!(
            term_control_head_directory_lookups(),
            0,
            "both exact product refusals avoid repeated head-directory scans"
        );

        drop(callable);
        drop(harness.server);
        service.close();
        await_closed(&service);
    }

    #[cfg(all(feature = "execution-word-jit", feature = "scoped-term-control-jit"))]
    #[test]
    fn cold_observations_keep_abi30_and_abi31_product_identity() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fib", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        let source = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(source) => source,
            BeamSourceIdentity::Synthetic => panic!("fixture has raw source identity"),
        };
        let head = module.functions.first().expect("fixture has an entry");
        let entry_ip = *module
            .label_offsets
            .get(&head.entry)
            .expect("fixture entry has an exact instruction pointer");
        let waiter = pending(service.submit(
            source,
            declaration(plan.limits()),
            WorkerBuild::Test(TestBuild::Complete {
                actual: actual(),
                drops: Arc::new(AtomicUsize::new(0)),
                panic_before_insert: false,
            }),
        ));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original exact callable");
        let abi30 = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30;
        let abi31 = dreamvm_native_code::NativeExecutionProduct::ScopedTermControlCounterLoopAbi31;
        assert!(!service.observe_cold_product_entry(&callable, entry_ip, head.arity, abi30));
        assert!(!service.observe_cold_product_entry(&callable, entry_ip, head.arity, abi31));
        {
            let mut state = lock(&service.inner.state);
            assert_eq!(
                cold_product_range(&state.cold_entries, source, entry_ip, head.arity, abi30).len(),
                1
            );
            assert_eq!(
                cold_product_range(&state.cold_entries, source, entry_ip, head.arity, abi31).len(),
                1
            );
            assert!(
                state
                    .cold_entries
                    .iter()
                    .flatten()
                    .any(|row| { row.product() == abi30 && row.generation.matches(&callable) })
            );
            let abi31_index =
                cold_product_range(&state.cold_entries, source, entry_ip, head.arity, abi31).start;
            state.cold_entries[abi31_index]
                .as_mut()
                .expect("ABI 3.1 retains its own row")
                .policy = ColdEntryPolicy::Pending;
        }
        assert!(!service.observe_cold_product_entry(&callable, entry_ip, head.arity, abi31));
        {
            let state = lock(&service.inner.state);
            let row = state.cold_entries[cold_product_range(
                &state.cold_entries,
                source,
                entry_ip,
                head.arity,
                abi31,
            )
            .start]
                .as_ref()
                .expect("ABI 3.1 row remains present");
            assert_eq!(row.count, 2);
            assert!(matches!(row.policy, ColdEntryPolicy::Observing));
            assert!(row.generation.matches(&callable));
        }
        drop(callable);
        drop(harness.server);
        service.close();
        await_closed(&service);
    }

    #[cfg(feature = "execution-word-jit")]
    #[test]
    fn cold_unsupported_heads_stop_preparation_but_transient_refusals_retry() {
        let bifs = BifTable::new();
        let plan = production_plan(&bifs);
        let module = lowered_fixture_module("fun_call_test", &bifs);
        let mut harness = real_binding_harness(&plan);
        let service = harness.provider.upgrade().expect("original paired owner");
        publish_real_binding_module(&mut harness, Arc::clone(&module));
        let callable = harness
            .server
            .admit_current_module(module.module_name())
            .expect("original callable");
        let entry = module
            .resolve_function(&erly_symbols::Atom::known("compose"), 2)
            .expect("unsupported dynamic fun entry");
        for _ in 0..7 {
            assert!(!service.observe_cold_integer_entry(&callable, entry, 2));
        }
        assert!(service.observe_cold_integer_entry(&callable, entry, 2));
        // The module has supported scalar heads, but dynamic fun dispatch remains
        // interpreted. Module preparation must not repeatedly retry this head.
        let waiter = pending(service.request_module(&module, &bifs, declaration(plan.limits())));
        assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
        drop(waiter);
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
}
