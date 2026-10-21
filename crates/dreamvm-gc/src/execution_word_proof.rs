//! Counter-first safe-backend proof for the selected execution word.
//!
//! This module is test-only. It owns stable boxed word blocks, mints fresh
//! process projection scopes, models caller-supplied complete stopped scans
//! before address or slot reuse, and rejects stale owner tickets. Scan
//! completeness is an explicit premise here; this backend is not coupled to
//! the runtime `RootInventory` and is not production authority. It does not
//! alter `ProcessHeap` or any production allocation and collection path.

use std::cell::Cell;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;

use dreamvm_term::{
    DecodedExecutionWord, DirectKind, DirectReference, ExecutionPrimaryTag, ExecutionWord,
    ExecutionWordError, ExecutionWordProof, ExternalKind, MAX_EXECUTION_EXTERNAL_OWNER_SLOT,
    ObjectKind, ObjectStorageControl, ObjectStorageWord, execution_word_proof,
};

fn word_proof() -> ExecutionWordProof {
    execution_word_proof()
}

type ThreadBound = PhantomData<Rc<()>>;
type ScopeBrand<'scope> = PhantomData<(fn(&'scope mut ()) -> &'scope mut (), Rc<()>)>;

trait AmbiguousIfSend<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfSend<()> for PhantomData<T> {}
impl<T: ?Sized + Send> AmbiguousIfSend<u8> for PhantomData<T> {}

trait AmbiguousIfSync<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfSync<()> for PhantomData<T> {}
impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for PhantomData<T> {}

macro_rules! assert_not_send {
    ($ty:ty) => {
        let _ = <PhantomData<$ty> as AmbiguousIfSend<_>>::proof;
    };
}

macro_rules! assert_not_sync {
    ($ty:ty) => {
        let _ = <PhantomData<$ty> as AmbiguousIfSync<_>>::proof;
    };
}

macro_rules! assert_not_send_sync {
    ($ty:ty) => {
        assert_not_send!($ty);
        assert_not_sync!($ty);
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutionObservationCounter {
    StructuralDecodes,
    DirectBlockProbes,
    DirectProjections,
    ExternalTicketChecks,
    ExternalSlotProbes,
    ExternalProjections,
    HeaderDecodes,
    ForwardingDecodes,
    MalformedRejections,
    AuthorityRejections,
    StaleRejections,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ExecutionWordObservation {
    structural_decodes: u64,
    direct_block_probes: u64,
    direct_projections: u64,
    external_ticket_checks: u64,
    external_slot_probes: u64,
    external_projections: u64,
    header_decodes: u64,
    forwarding_decodes: u64,
    malformed_rejections: u64,
    authority_rejections: u64,
    stale_rejections: u64,
}

impl ExecutionWordObservation {
    fn add(counter: &mut u64, kind: ExecutionObservationCounter) -> Result<(), SafeBackendError> {
        *counter = counter
            .checked_add(1)
            .ok_or(SafeBackendError::ObservationOverflow(kind))?;
        Ok(())
    }

    fn structural_decode(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.structural_decodes,
            ExecutionObservationCounter::StructuralDecodes,
        )
    }

    fn direct_probe(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.direct_block_probes,
            ExecutionObservationCounter::DirectBlockProbes,
        )
    }

    fn direct_projection(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.direct_projections,
            ExecutionObservationCounter::DirectProjections,
        )
    }

    fn external_ticket_check(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.external_ticket_checks,
            ExecutionObservationCounter::ExternalTicketChecks,
        )
    }

    fn external_slot_probe(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.external_slot_probes,
            ExecutionObservationCounter::ExternalSlotProbes,
        )
    }

    fn external_projection(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.external_projections,
            ExecutionObservationCounter::ExternalProjections,
        )
    }

    fn header_decode(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.header_decodes,
            ExecutionObservationCounter::HeaderDecodes,
        )
    }

    fn forwarding_decode(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.forwarding_decodes,
            ExecutionObservationCounter::ForwardingDecodes,
        )
    }

    fn malformed_rejection(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.malformed_rejections,
            ExecutionObservationCounter::MalformedRejections,
        )
    }

    fn authority_rejection(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.authority_rejections,
            ExecutionObservationCounter::AuthorityRejections,
        )
    }

    fn stale_rejection(&mut self) -> Result<(), SafeBackendError> {
        Self::add(
            &mut self.stale_rejections,
            ExecutionObservationCounter::StaleRejections,
        )
    }

    fn reject_malformed<T>(&mut self, error: SafeBackendError) -> Result<T, SafeBackendError> {
        self.malformed_rejection()?;
        Err(error)
    }

    fn reject_authority<T>(&mut self, error: SafeBackendError) -> Result<T, SafeBackendError> {
        self.authority_rejection()?;
        Err(error)
    }

    fn reject_stale<T>(&mut self, error: SafeBackendError) -> Result<T, SafeBackendError> {
        self.stale_rejection()?;
        Err(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SafeBackendError {
    ObservationOverflow(ExecutionObservationCounter),
    Word(ExecutionWordError),
    EmptyBlock,
    BoundaryLengthMismatch,
    WrongWordClass,
    OutsideProcessBlock(u64),
    NotObjectStart(u64),
    WrongDirectKind {
        expected: DirectKind,
        actual: DirectKind,
    },
    ForeignProcessOwner,
    StaleProcessGeneration {
        expected: NonZeroU64,
        actual: NonZeroU64,
    },
    ProcessGenerationExhausted,
    ProcessReplacementTerminal,
    ProcessEdgesRemain(u64),
    StaleProcessQuiescence,
    ForeignExternalTable,
    StaleExternalGeneration {
        expected: NonZeroU64,
        actual: NonZeroU64,
    },
    StaleExternalEpoch {
        expected: NonZeroU64,
        actual: NonZeroU64,
    },
    ExternalEpochExhausted,
    ExternalReplacementTerminal,
    InvalidOwnerSlot(u32),
    MissingOwnerSlot(u32),
    ExternalEdgesRemain {
        slot: u32,
        edges: u64,
    },
    StaleExternalQuiescence,
    ZeroObjectWords,
    ExternalObjectOutsideOwner {
        offset: u64,
        object_words: u64,
        owner_words: u64,
    },
    ArithmeticOverflow,
    ForwardOutsideToSpace {
        offset: u64,
        to_space_words: u64,
    },
}

fn decode_execution_observed(
    raw: u64,
    observation: &mut ExecutionWordObservation,
) -> Result<DecodedExecutionWord, SafeBackendError> {
    observation.structural_decode()?;
    word_proof()
        .classify_raw(raw)
        .map_err(SafeBackendError::Word)
        .or_else(|error| observation.reject_malformed(error))
}

struct ProcessAccessTicket {
    owner: Arc<()>,
    generation: NonZeroU64,
    _thread_bound: ThreadBound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProjectedProcessWord<'heap> {
    index: usize,
    word: &'heap ObjectStorageWord,
    pointer: std::ptr::NonNull<ObjectStorageWord>,
    _thread_bound: ThreadBound,
}

struct SafeExecutionHeap {
    owner: Arc<()>,
    generation: NonZeroU64,
    replacement_terminal: bool,
    words: Box<[ObjectStorageWord]>,
    starts: Box<[Option<DirectKind>]>,
    _not_sync: PhantomData<Cell<()>>,
}

impl SafeExecutionHeap {
    fn new(
        generation: NonZeroU64,
        words: Vec<ObjectStorageWord>,
        starts: Vec<Option<DirectKind>>,
    ) -> Result<Self, SafeBackendError> {
        if words.is_empty() {
            return Err(SafeBackendError::EmptyBlock);
        }
        if words.len() != starts.len() {
            return Err(SafeBackendError::BoundaryLengthMismatch);
        }
        Ok(Self {
            owner: Arc::new(()),
            generation,
            replacement_terminal: false,
            words: words.into_boxed_slice(),
            starts: starts.into_boxed_slice(),
            _not_sync: PhantomData,
        })
    }

    fn access_ticket(&self) -> ProcessAccessTicket {
        ProcessAccessTicket {
            owner: Arc::clone(&self.owner),
            generation: self.generation,
            _thread_bound: PhantomData,
        }
    }

    fn with_projection_scope<R>(
        &self,
        run: impl for<'scope> FnOnce(ProcessProjectionScope<'_, 'scope>) -> R,
    ) -> R {
        run(ProcessProjectionScope {
            heap: self,
            ticket: self.access_ticket(),
            _scope: PhantomData,
        })
    }

    fn project_with_ticket<'heap>(
        &'heap self,
        word: ExecutionWord,
        ticket: &ProcessAccessTicket,
        observation: &mut ExecutionWordObservation,
    ) -> Result<ProjectedProcessWord<'heap>, SafeBackendError> {
        self.project_raw_with_ticket(word_proof().execution_bits(word), ticket, observation)
    }

    fn project_raw_with_ticket<'heap>(
        &'heap self,
        raw: u64,
        ticket: &ProcessAccessTicket,
        observation: &mut ExecutionWordObservation,
    ) -> Result<ProjectedProcessWord<'heap>, SafeBackendError> {
        let decoded = decode_execution_observed(raw, observation)?;
        let DecodedExecutionWord::Direct(reference) = decoded else {
            return observation.reject_authority(SafeBackendError::WrongWordClass);
        };
        if !Arc::ptr_eq(&self.owner, &ticket.owner) {
            return observation.reject_authority(SafeBackendError::ForeignProcessOwner);
        }
        if self.generation != ticket.generation {
            return observation.reject_stale(SafeBackendError::StaleProcessGeneration {
                expected: self.generation,
                actual: ticket.generation,
            });
        }
        self.project_reference(reference, observation)
    }

    fn project_reference<'heap>(
        &'heap self,
        reference: DirectReference,
        observation: &mut ExecutionWordObservation,
    ) -> Result<ProjectedProcessWord<'heap>, SafeBackendError> {
        observation.direct_probe()?;
        let base_pointer = self.words.as_ptr();
        let Ok(base) = u64::try_from(base_pointer.addr()) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        let Some(byte_len) = u64::try_from(self.words.len())
            .ok()
            .and_then(|words| words.checked_mul(8))
        else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        let end = u128::from(base) + u128::from(byte_len);
        let address = reference.address();
        let address_end = u128::from(address) + 8;
        if address < base || address_end > end {
            return observation.reject_authority(SafeBackendError::OutsideProcessBlock(address));
        }
        let Some(delta) = address.checked_sub(base) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        if delta & 0b111 != 0 {
            return observation.reject_authority(SafeBackendError::NotObjectStart(address));
        }
        let Ok(index) = usize::try_from(delta / 8) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        let Some(expected_kind) = self.starts[index] else {
            return observation.reject_authority(SafeBackendError::NotObjectStart(address));
        };
        if expected_kind != reference.kind() {
            return observation.reject_authority(SafeBackendError::WrongDirectKind {
                expected: expected_kind,
                actual: reference.kind(),
            });
        }

        let Ok(address) = usize::try_from(address) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        let recovered = base_pointer.with_addr(address);
        let expected = std::ptr::from_ref(&self.words[index]);
        assert!(std::ptr::eq(recovered, expected));
        observation.direct_projection()?;
        Ok(ProjectedProcessWord {
            index,
            word: &self.words[index],
            pointer: std::ptr::NonNull::from(&self.words[index]),
            _thread_bound: PhantomData,
        })
    }

    fn begin_root_and_interior_scan(&self) -> ProcessEdgeScan {
        ProcessEdgeScan {
            owner: Arc::clone(&self.owner),
            generation: self.generation,
            base: self.words.as_ptr().addr(),
            words: self.words.len(),
            live_edges: 0,
            _thread_bound: PhantomData,
        }
    }

    fn replace_quiescent(
        &mut self,
        proof: ProcessQuiescence,
        words: Vec<ObjectStorageWord>,
        starts: Vec<Option<DirectKind>>,
    ) -> Result<(), SafeBackendError> {
        if self.replacement_terminal {
            return Err(SafeBackendError::ProcessReplacementTerminal);
        }
        if !Arc::ptr_eq(&self.owner, &proof.owner) || self.generation != proof.generation {
            return Err(SafeBackendError::StaleProcessQuiescence);
        }
        let Some(next) = self
            .generation
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
        else {
            self.replacement_terminal = true;
            return Err(SafeBackendError::ProcessGenerationExhausted);
        };
        let replacement = Self::new(next, words, starts)?;
        self.generation = next;
        self.words = replacement.words;
        self.starts = replacement.starts;
        Ok(())
    }
}

struct ProcessProjectionScope<'heap, 'scope> {
    heap: &'heap SafeExecutionHeap,
    ticket: ProcessAccessTicket,
    _scope: ScopeBrand<'scope>,
}

impl ProcessProjectionScope<'_, '_> {
    fn direct_word_at(&self, index: usize) -> Result<ExecutionWord, SafeBackendError> {
        let kind = self.starts_kind(index)?;
        word_proof()
            .direct(std::ptr::NonNull::from(&self.heap.words[index]), kind)
            .map_err(SafeBackendError::Word)
    }

    fn starts_kind(&self, index: usize) -> Result<DirectKind, SafeBackendError> {
        self.heap
            .starts
            .get(index)
            .copied()
            .flatten()
            .ok_or(SafeBackendError::NotObjectStart(
                u64::try_from(index).unwrap_or(u64::MAX),
            ))
    }

    fn project<'heap>(
        &'heap self,
        word: ExecutionWord,
        observation: &mut ExecutionWordObservation,
    ) -> Result<ProjectedProcessWord<'heap>, SafeBackendError> {
        self.heap
            .project_with_ticket(word, &self.ticket, observation)
    }
}

struct ProcessEdgeScan {
    owner: Arc<()>,
    generation: NonZeroU64,
    base: usize,
    words: usize,
    live_edges: u64,
    _thread_bound: ThreadBound,
}

impl ProcessEdgeScan {
    fn record_live_word(&mut self, word: ExecutionWord) -> Result<(), SafeBackendError> {
        let DecodedExecutionWord::Direct(reference) = word_proof()
            .classify(word)
            .map_err(SafeBackendError::Word)?
        else {
            return Ok(());
        };
        let start =
            u128::from(u64::try_from(self.base).map_err(|_| SafeBackendError::ArithmeticOverflow)?);
        let bytes = u128::try_from(self.words)
            .ok()
            .and_then(|words| words.checked_mul(8))
            .ok_or(SafeBackendError::ArithmeticOverflow)?;
        let address = u128::from(reference.address());
        if address >= start && address < start + bytes {
            self.live_edges = self
                .live_edges
                .checked_add(1)
                .ok_or(SafeBackendError::ArithmeticOverflow)?;
        }
        Ok(())
    }

    fn complete_root_and_interior_scan(self) -> CompletedProcessEdgeScan {
        CompletedProcessEdgeScan {
            owner: self.owner,
            generation: self.generation,
            live_edges: self.live_edges,
            _thread_bound: PhantomData,
        }
    }
}

struct CompletedProcessEdgeScan {
    owner: Arc<()>,
    generation: NonZeroU64,
    live_edges: u64,
    _thread_bound: ThreadBound,
}

impl CompletedProcessEdgeScan {
    fn prove_quiescent(self) -> Result<ProcessQuiescence, SafeBackendError> {
        if self.live_edges != 0 {
            return Err(SafeBackendError::ProcessEdgesRemain(self.live_edges));
        }
        Ok(ProcessQuiescence {
            owner: self.owner,
            generation: self.generation,
            _thread_bound: PhantomData,
        })
    }
}

struct ProcessQuiescence {
    owner: Arc<()>,
    generation: NonZeroU64,
    _thread_bound: ThreadBound,
}

struct ExternalAccessTicket {
    table: Arc<()>,
    generation: NonZeroU64,
    epoch: NonZeroU64,
    _thread_bound: ThreadBound,
}

struct SafeExternalOwner {
    generation: NonZeroU64,
    words: Box<[ObjectStorageWord]>,
}

struct SafeExternalTable {
    table: Arc<()>,
    generation: NonZeroU64,
    epoch: NonZeroU64,
    replacement_terminal: bool,
    slots: Vec<Option<SafeExternalOwner>>,
    _not_sync: PhantomData<Cell<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProjectedExternalWord<'owner> {
    kind: ExternalKind,
    owner_generation: NonZeroU64,
    word: &'owner ObjectStorageWord,
    _thread_bound: ThreadBound,
}

impl SafeExternalTable {
    fn new(generation: NonZeroU64, epoch: NonZeroU64) -> Self {
        Self {
            table: Arc::new(()),
            generation,
            epoch,
            replacement_terminal: false,
            slots: Vec::new(),
            _not_sync: PhantomData,
        }
    }

    fn ticket(&self) -> ExternalAccessTicket {
        ExternalAccessTicket {
            table: Arc::clone(&self.table),
            generation: self.generation,
            epoch: self.epoch,
            _thread_bound: PhantomData,
        }
    }

    fn attach(&mut self, owner: SafeExternalOwner) -> Result<u32, SafeBackendError> {
        let slot = self
            .slots
            .len()
            .checked_add(1)
            .and_then(|slot| u32::try_from(slot).ok())
            .ok_or(SafeBackendError::ArithmeticOverflow)?;
        if slot > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
            return Err(SafeBackendError::InvalidOwnerSlot(slot));
        }
        self.slots.push(Some(owner));
        Ok(slot)
    }

    fn validate_ticket(
        &self,
        ticket: &ExternalAccessTicket,
        observation: &mut ExecutionWordObservation,
    ) -> Result<(), SafeBackendError> {
        observation.external_ticket_check()?;
        if !Arc::ptr_eq(&self.table, &ticket.table) {
            return observation.reject_authority(SafeBackendError::ForeignExternalTable);
        }
        if self.generation != ticket.generation {
            return observation.reject_stale(SafeBackendError::StaleExternalGeneration {
                expected: self.generation,
                actual: ticket.generation,
            });
        }
        if self.epoch != ticket.epoch {
            return observation.reject_stale(SafeBackendError::StaleExternalEpoch {
                expected: self.epoch,
                actual: ticket.epoch,
            });
        }
        Ok(())
    }

    fn resolve<'owner>(
        &'owner self,
        word: ExecutionWord,
        ticket: &ExternalAccessTicket,
        object_words: u64,
        observation: &mut ExecutionWordObservation,
    ) -> Result<ProjectedExternalWord<'owner>, SafeBackendError> {
        self.resolve_raw(
            word_proof().execution_bits(word),
            ticket,
            object_words,
            observation,
        )
    }

    fn resolve_raw<'owner>(
        &'owner self,
        raw: u64,
        ticket: &ExternalAccessTicket,
        object_words: u64,
        observation: &mut ExecutionWordObservation,
    ) -> Result<ProjectedExternalWord<'owner>, SafeBackendError> {
        let decoded = decode_execution_observed(raw, observation)?;
        let DecodedExecutionWord::External(reference) = decoded else {
            return observation.reject_authority(SafeBackendError::WrongWordClass);
        };
        if object_words == 0 {
            return observation.reject_authority(SafeBackendError::ZeroObjectWords);
        }
        self.validate_ticket(ticket, observation)?;
        observation.external_slot_probe()?;
        let Ok(index) = usize::try_from(reference.owner_slot() - 1) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        let Some(owner) = self.slots.get(index).and_then(Option::as_ref) else {
            return observation
                .reject_authority(SafeBackendError::MissingOwnerSlot(reference.owner_slot()));
        };
        let Some(end) = reference.word_offset().checked_add(object_words) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        let Ok(owner_words) = u64::try_from(owner.words.len()) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        if end > owner_words {
            return observation.reject_authority(SafeBackendError::ExternalObjectOutsideOwner {
                offset: reference.word_offset(),
                object_words,
                owner_words,
            });
        }
        let Ok(offset) = usize::try_from(reference.word_offset()) else {
            return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
        };
        observation.external_projection()?;
        Ok(ProjectedExternalWord {
            kind: reference.kind(),
            owner_generation: owner.generation,
            word: &owner.words[offset],
            _thread_bound: PhantomData,
        })
    }

    fn begin_root_manifest_and_interior_scan(
        &self,
        ticket: ExternalAccessTicket,
    ) -> Result<ExternalEdgeScan, SafeBackendError> {
        let mut ignored = ExecutionWordObservation::default();
        self.validate_ticket(&ticket, &mut ignored)?;
        Ok(ExternalEdgeScan {
            ticket,
            occupied: self.slots.iter().map(Option::is_some).collect(),
            edges: vec![0; self.slots.len()],
            _thread_bound: PhantomData,
        })
    }

    fn replace_quiescent(
        &mut self,
        proof: ExternalQuiescence,
        owner: SafeExternalOwner,
    ) -> Result<(), SafeBackendError> {
        if self.replacement_terminal {
            return Err(SafeBackendError::ExternalReplacementTerminal);
        }
        let mut ignored = ExecutionWordObservation::default();
        self.validate_ticket(&proof.ticket, &mut ignored)
            .map_err(|_| SafeBackendError::StaleExternalQuiescence)?;
        let index =
            usize::try_from(proof.slot - 1).map_err(|_| SafeBackendError::ArithmeticOverflow)?;
        if !self.slots.get(index).is_some_and(Option::is_some) {
            return Err(SafeBackendError::MissingOwnerSlot(proof.slot));
        }
        let Some(next) = self.epoch.get().checked_add(1).and_then(NonZeroU64::new) else {
            self.replacement_terminal = true;
            return Err(SafeBackendError::ExternalEpochExhausted);
        };
        self.slots[index] = Some(owner);
        self.epoch = next;
        Ok(())
    }
}

struct ExternalEdgeScan {
    ticket: ExternalAccessTicket,
    occupied: Vec<bool>,
    edges: Vec<u64>,
    _thread_bound: ThreadBound,
}

impl ExternalEdgeScan {
    fn record_live_word(&mut self, word: ExecutionWord) -> Result<(), SafeBackendError> {
        let DecodedExecutionWord::External(reference) = word_proof()
            .classify(word)
            .map_err(SafeBackendError::Word)?
        else {
            return Ok(());
        };
        let index = usize::try_from(reference.owner_slot() - 1)
            .map_err(|_| SafeBackendError::ArithmeticOverflow)?;
        if !self.occupied.get(index).copied().unwrap_or(false) {
            return Err(SafeBackendError::MissingOwnerSlot(reference.owner_slot()));
        }
        self.edges[index] = self.edges[index]
            .checked_add(1)
            .ok_or(SafeBackendError::ArithmeticOverflow)?;
        Ok(())
    }

    fn complete_root_manifest_and_interior_scan(self) -> CompletedExternalEdgeScan {
        CompletedExternalEdgeScan {
            ticket: self.ticket,
            occupied: self.occupied,
            edges: self.edges,
            _thread_bound: PhantomData,
        }
    }
}

struct CompletedExternalEdgeScan {
    ticket: ExternalAccessTicket,
    occupied: Vec<bool>,
    edges: Vec<u64>,
    _thread_bound: ThreadBound,
}

impl CompletedExternalEdgeScan {
    fn prove_quiescent(self, slot: u32) -> Result<ExternalQuiescence, SafeBackendError> {
        if slot == 0 {
            return Err(SafeBackendError::InvalidOwnerSlot(slot));
        }
        let index = usize::try_from(slot - 1).map_err(|_| SafeBackendError::ArithmeticOverflow)?;
        if !self.occupied.get(index).copied().unwrap_or(false) {
            return Err(SafeBackendError::MissingOwnerSlot(slot));
        }
        if self.edges[index] != 0 {
            return Err(SafeBackendError::ExternalEdgesRemain {
                slot,
                edges: self.edges[index],
            });
        }
        Ok(ExternalQuiescence {
            ticket: self.ticket,
            slot,
            _thread_bound: PhantomData,
        })
    }
}

struct ExternalQuiescence {
    ticket: ExternalAccessTicket,
    slot: u32,
    _thread_bound: ThreadBound,
}

fn resolve_forwarding(
    word: ObjectStorageWord,
    to_space_words: u64,
    observation: &mut ExecutionWordObservation,
) -> Result<u64, SafeBackendError> {
    observation.forwarding_decode()?;
    let control = match word_proof().classify_control(word) {
        Ok(control) => control,
        Err(error) => {
            return observation.reject_malformed(SafeBackendError::Word(error));
        }
    };
    let ObjectStorageControl::Forwarding {
        to_space_word_offset,
    } = control
    else {
        return observation.reject_authority(SafeBackendError::WrongWordClass);
    };
    if to_space_word_offset >= to_space_words {
        return observation.reject_authority(SafeBackendError::ForwardOutsideToSpace {
            offset: to_space_word_offset,
            to_space_words,
        });
    }
    to_space_word_offset
        .checked_mul(8)
        .ok_or(SafeBackendError::ArithmeticOverflow)
}

fn scan_header(
    words: &[ObjectStorageWord],
    index: usize,
    observation: &mut ExecutionWordObservation,
) -> Result<u64, SafeBackendError> {
    observation.header_decode()?;
    let Some(word) = words.get(index) else {
        return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
    };
    let control = match word_proof().classify_control(*word) {
        Ok(control) => control,
        Err(error) => {
            return observation.reject_malformed(SafeBackendError::Word(error));
        }
    };
    let ObjectStorageControl::Header(header) = control else {
        return observation.reject_authority(SafeBackendError::WrongWordClass);
    };
    let Ok(index) = u64::try_from(index) else {
        return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
    };
    let Ok(owner_words) = u64::try_from(words.len()) else {
        return observation.reject_authority(SafeBackendError::ArithmeticOverflow);
    };
    match header.checked_end_word(index, owner_words) {
        Ok(end) => Ok(end),
        Err(error) => observation.reject_authority(SafeBackendError::Word(error)),
    }
}

fn nz(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("test generation is nonzero")
}

fn tuple_block(generation: u64) -> SafeExecutionHeap {
    SafeExecutionHeap::new(
        nz(generation),
        vec![
            word_proof().object_header(ObjectKind::Tuple, 1).unwrap(),
            word_proof().execution_storage(word_proof().nil()),
        ],
        vec![Some(DirectKind::Boxed), None],
    )
    .unwrap()
}

#[test]
fn storage_owners_are_send_only_and_proof_authority_is_thread_bound() {
    fn assert_send<T: Send>() {}

    assert_send::<SafeExecutionHeap>();
    assert_not_sync!(SafeExecutionHeap);
    assert_send::<SafeExternalTable>();
    assert_not_sync!(SafeExternalTable);

    assert_not_send_sync!(ExecutionWordProof);
    assert_not_send_sync!(ProcessAccessTicket);
    assert_not_send_sync!(ProjectedProcessWord<'static>);
    assert_not_send_sync!(ProcessProjectionScope<'static, 'static>);
    assert_not_send_sync!(ProcessEdgeScan);
    assert_not_send_sync!(CompletedProcessEdgeScan);
    assert_not_send_sync!(ProcessQuiescence);
    assert_not_send_sync!(ExternalAccessTicket);
    assert_not_send_sync!(ProjectedExternalWord<'static>);
    assert_not_send_sync!(ExternalEdgeScan);
    assert_not_send_sync!(CompletedExternalEdgeScan);
    assert_not_send_sync!(ExternalQuiescence);
}

#[test]
fn direct_projection_uses_owner_provenance_and_zero_external_work() {
    let heap = tuple_block(7);
    let mut observation = ExecutionWordObservation::default();
    heap.with_projection_scope(|scope| {
        let word = scope.direct_word_at(0).unwrap();
        let projection = scope.project(word, &mut observation).unwrap();
        assert_eq!(projection.index, 0);
        assert_eq!(
            word_proof().object_bits(*projection.word),
            word_proof().object_bits(heap.words[0])
        );
        assert_eq!(projection.pointer, std::ptr::NonNull::from(&heap.words[0]));
    });

    assert_eq!(observation.structural_decodes, 1);
    assert_eq!(observation.direct_block_probes, 1);
    assert_eq!(observation.direct_projections, 1);
    assert_eq!(observation.external_ticket_checks, 0);
    assert_eq!(observation.external_slot_probes, 0);
    assert_eq!(observation.external_projections, 0);
}

#[test]
fn observation_overflow_invalidates_the_packet_before_backend_work() {
    let heap = tuple_block(7);
    let word = heap.with_projection_scope(|scope| scope.direct_word_at(0).unwrap());
    let mut observation = ExecutionWordObservation {
        structural_decodes: u64::MAX,
        ..ExecutionWordObservation::default()
    };
    assert_eq!(
        heap.project_with_ticket(word, &heap.access_ticket(), &mut observation),
        Err(SafeBackendError::ObservationOverflow(
            ExecutionObservationCounter::StructuralDecodes,
        ))
    );
    assert_eq!(observation.structural_decodes, u64::MAX);
    assert_eq!(observation.direct_block_probes, 0);
}

#[test]
fn malformed_and_wrong_class_attempts_have_exact_rejection_denominators() {
    let heap = tuple_block(7);
    let malformed_execution = (3_u64 << 3) | ExecutionPrimaryTag::Special.bits();
    let mut execution_observation = ExecutionWordObservation::default();
    assert_eq!(
        heap.project_raw_with_ticket(
            malformed_execution,
            &heap.access_ticket(),
            &mut execution_observation,
        ),
        Err(SafeBackendError::Word(ExecutionWordError::UnknownSpecial(
            3
        )))
    );
    assert_eq!(execution_observation.structural_decodes, 1);
    assert_eq!(execution_observation.malformed_rejections, 1);
    assert_eq!(execution_observation.authority_rejections, 0);
    assert_eq!(execution_observation.direct_block_probes, 0);

    let malformed_control = word_proof().object_word(ExecutionPrimaryTag::HeapControl.bits());
    let mut header_observation = ExecutionWordObservation::default();
    assert_eq!(
        scan_header(&[malformed_control], 0, &mut header_observation),
        Err(SafeBackendError::Word(
            ExecutionWordError::UnknownObjectKind(0),
        ))
    );
    assert_eq!(header_observation.header_decodes, 1);
    assert_eq!(header_observation.malformed_rejections, 1);
    assert_eq!(header_observation.authority_rejections, 0);

    let mut forwarding_observation = ExecutionWordObservation::default();
    assert_eq!(
        resolve_forwarding(malformed_control, 1, &mut forwarding_observation),
        Err(SafeBackendError::Word(
            ExecutionWordError::UnknownObjectKind(0),
        ))
    );
    assert_eq!(forwarding_observation.forwarding_decodes, 1);
    assert_eq!(forwarding_observation.malformed_rejections, 1);
    assert_eq!(forwarding_observation.authority_rejections, 0);

    let mut wrong_header_observation = ExecutionWordObservation::default();
    assert_eq!(
        scan_header(&[word_proof().free()], 0, &mut wrong_header_observation,),
        Err(SafeBackendError::WrongWordClass)
    );
    assert_eq!(wrong_header_observation.header_decodes, 1);
    assert_eq!(wrong_header_observation.malformed_rejections, 0);
    assert_eq!(wrong_header_observation.authority_rejections, 1);

    let header = word_proof().object_header(ObjectKind::Tuple, 0).unwrap();
    let mut wrong_forward_observation = ExecutionWordObservation::default();
    assert_eq!(
        resolve_forwarding(header, 1, &mut wrong_forward_observation),
        Err(SafeBackendError::WrongWordClass)
    );
    assert_eq!(wrong_forward_observation.forwarding_decodes, 1);
    assert_eq!(wrong_forward_observation.malformed_rejections, 0);
    assert_eq!(wrong_forward_observation.authority_rejections, 1);
}

#[test]
fn direct_projection_rejects_foreign_nonboundary_and_wrong_kind_words() {
    let first = tuple_block(1);
    let second = tuple_block(1);
    let foreign = first.with_projection_scope(|scope| scope.direct_word_at(0).unwrap());
    let mut observation = ExecutionWordObservation::default();
    second.with_projection_scope(|scope| {
        assert!(matches!(
            scope.project(foreign, &mut observation),
            Err(SafeBackendError::OutsideProcessBlock(_))
        ));
    });

    let interior = word_proof()
        .direct(std::ptr::NonNull::from(&first.words[1]), DirectKind::Boxed)
        .unwrap();
    first.with_projection_scope(|scope| {
        assert!(matches!(
            scope.project(interior, &mut observation),
            Err(SafeBackendError::NotObjectStart(_))
        ));
        let wrong = word_proof()
            .direct(std::ptr::NonNull::from(&first.words[0]), DirectKind::Cons)
            .unwrap();
        assert_eq!(
            scope.project(wrong, &mut observation),
            Err(SafeBackendError::WrongDirectKind {
                expected: DirectKind::Boxed,
                actual: DirectKind::Cons,
            })
        );
    });

    let second_word = second.with_projection_scope(|scope| scope.direct_word_at(0).unwrap());
    let foreign_ticket = first.access_ticket();
    let mut foreign_observation = ExecutionWordObservation::default();
    assert_eq!(
        second.project_with_ticket(second_word, &foreign_ticket, &mut foreign_observation),
        Err(SafeBackendError::ForeignProcessOwner)
    );
    assert_eq!(foreign_observation.structural_decodes, 1);
    assert_eq!(foreign_observation.direct_block_probes, 0);
}

#[test]
fn direct_block_reuse_requires_complete_quiescence_and_rejects_stale_scope() {
    let mut heap = tuple_block(41);
    let old_ticket = heap.access_ticket();
    let word = heap.with_projection_scope(|scope| scope.direct_word_at(0).unwrap());

    let mut live_scan = heap.begin_root_and_interior_scan();
    live_scan.record_live_word(word).unwrap();
    assert!(matches!(
        live_scan
            .complete_root_and_interior_scan()
            .prove_quiescent(),
        Err(SafeBackendError::ProcessEdgesRemain(1))
    ));

    let proof = heap
        .begin_root_and_interior_scan()
        .complete_root_and_interior_scan()
        .prove_quiescent()
        .unwrap();
    heap.replace_quiescent(
        proof,
        vec![
            word_proof().execution_storage(word_proof().nil()),
            word_proof().execution_storage(word_proof().nil()),
        ],
        vec![Some(DirectKind::Cons), None],
    )
    .unwrap();

    let mut observation = ExecutionWordObservation::default();
    assert_eq!(
        heap.project_with_ticket(word, &old_ticket, &mut observation),
        Err(SafeBackendError::StaleProcessGeneration {
            expected: nz(42),
            actual: nz(41),
        })
    );
    assert_eq!(observation.stale_rejections, 1);
    assert_eq!(observation.direct_block_probes, 0);
}

#[test]
fn process_generation_exhaustion_is_terminal_without_replacement() {
    let mut heap = tuple_block(u64::MAX);
    let original = word_proof().object_bits(heap.words[0]);
    let proof = heap
        .begin_root_and_interior_scan()
        .complete_root_and_interior_scan()
        .prove_quiescent()
        .unwrap();
    assert_eq!(
        heap.replace_quiescent(
            proof,
            vec![word_proof().execution_storage(word_proof().nil())],
            vec![Some(DirectKind::Cons)],
        ),
        Err(SafeBackendError::ProcessGenerationExhausted)
    );
    assert_eq!(word_proof().object_bits(heap.words[0]), original);
    assert!(heap.replacement_terminal);
}

#[test]
fn external_projection_checks_ticket_slot_bounds_and_identical_words() {
    let mut table = SafeExternalTable::new(nz(11), nz(17));
    let header = word_proof().object_header(ObjectKind::Tuple, 1).unwrap();
    let slot = table
        .attach(SafeExternalOwner {
            generation: nz(u64::MAX),
            words: vec![header, word_proof().execution_storage(word_proof().nil())]
                .into_boxed_slice(),
        })
        .unwrap();
    let word = word_proof().external(ExternalKind::Boxed, slot, 0).unwrap();
    let mut observation = ExecutionWordObservation::default();
    let projected = table
        .resolve(word, &table.ticket(), 2, &mut observation)
        .unwrap();
    assert_eq!(projected.kind, ExternalKind::Boxed);
    assert_eq!(projected.owner_generation, nz(u64::MAX));
    assert_eq!(
        word_proof().object_bits(*projected.word),
        word_proof().object_bits(header)
    );
    assert_eq!(observation.structural_decodes, 1);
    assert_eq!(observation.external_ticket_checks, 1);
    assert_eq!(observation.external_slot_probes, 1);
    assert_eq!(observation.external_projections, 1);

    assert!(matches!(
        table.resolve(word, &table.ticket(), 3, &mut observation),
        Err(SafeBackendError::ExternalObjectOutsideOwner { .. })
    ));

    let mut stale_generation = table.ticket();
    stale_generation.generation = nz(10);
    let mut stale_observation = ExecutionWordObservation::default();
    assert_eq!(
        table.resolve(word, &stale_generation, 1, &mut stale_observation),
        Err(SafeBackendError::StaleExternalGeneration {
            expected: nz(11),
            actual: nz(10),
        })
    );
    assert_eq!(stale_observation.external_ticket_checks, 1);
    assert_eq!(stale_observation.stale_rejections, 1);
    assert_eq!(stale_observation.external_slot_probes, 0);

    let foreign_table = SafeExternalTable::new(nz(11), nz(17));
    let mut rejected = ExecutionWordObservation::default();
    assert_eq!(
        table.resolve(word, &foreign_table.ticket(), 1, &mut rejected),
        Err(SafeBackendError::ForeignExternalTable)
    );
    assert_eq!(rejected.external_ticket_checks, 1);
    assert_eq!(rejected.external_slot_probes, 0);

    let missing = word_proof()
        .external(ExternalKind::Boxed, slot + 1, 0)
        .unwrap();
    let mut missing_observation = ExecutionWordObservation::default();
    assert_eq!(
        table.resolve(missing, &table.ticket(), 1, &mut missing_observation),
        Err(SafeBackendError::MissingOwnerSlot(slot + 1))
    );
    assert_eq!(missing_observation.external_slot_probes, 1);

    let overflow_word = word_proof().external(ExternalKind::Boxed, slot, 1).unwrap();
    let mut overflow_observation = ExecutionWordObservation::default();
    assert_eq!(
        table.resolve(
            overflow_word,
            &table.ticket(),
            u64::MAX,
            &mut overflow_observation,
        ),
        Err(SafeBackendError::ArithmeticOverflow)
    );
}

#[test]
fn external_slot_reuse_requires_complete_quiescence_and_rejects_stale_ticket() {
    let mut table = SafeExternalTable::new(nz(5), nz(9));
    let slot = table
        .attach(SafeExternalOwner {
            generation: nz(101),
            words: vec![word_proof().execution_storage(word_proof().nil())].into_boxed_slice(),
        })
        .unwrap();
    let word = word_proof().external(ExternalKind::Cons, slot, 0).unwrap();
    let old_ticket = table.ticket();

    let mut live_scan = table
        .begin_root_manifest_and_interior_scan(table.ticket())
        .unwrap();
    live_scan.record_live_word(word).unwrap();
    assert!(matches!(
        live_scan
            .complete_root_manifest_and_interior_scan()
            .prove_quiescent(slot),
        Err(SafeBackendError::ExternalEdgesRemain {
            slot: rejected_slot,
            edges: 1,
        }) if rejected_slot == slot
    ));

    let proof = table
        .begin_root_manifest_and_interior_scan(table.ticket())
        .unwrap()
        .complete_root_manifest_and_interior_scan()
        .prove_quiescent(slot)
        .unwrap();
    table
        .replace_quiescent(
            proof,
            SafeExternalOwner {
                generation: nz(102),
                words: vec![word_proof().execution_storage(word_proof().nil())].into_boxed_slice(),
            },
        )
        .unwrap();

    let mut observation = ExecutionWordObservation::default();
    assert_eq!(
        table.resolve(word, &old_ticket, 1, &mut observation),
        Err(SafeBackendError::StaleExternalEpoch {
            expected: nz(10),
            actual: nz(9),
        })
    );
    assert_eq!(observation.stale_rejections, 1);
    assert_eq!(observation.external_slot_probes, 0);
}

#[test]
fn external_epoch_exhaustion_is_terminal_without_replacement() {
    let mut table = SafeExternalTable::new(nz(1), nz(u64::MAX));
    let slot = table
        .attach(SafeExternalOwner {
            generation: nz(1),
            words: vec![word_proof().execution_storage(word_proof().nil())].into_boxed_slice(),
        })
        .unwrap();
    let proof = table
        .begin_root_manifest_and_interior_scan(table.ticket())
        .unwrap()
        .complete_root_manifest_and_interior_scan()
        .prove_quiescent(slot)
        .unwrap();
    assert_eq!(
        table.replace_quiescent(
            proof,
            SafeExternalOwner {
                generation: nz(2),
                words: vec![word_proof().execution_storage(word_proof().nil())].into_boxed_slice(),
            },
        ),
        Err(SafeBackendError::ExternalEpochExhausted)
    );
    assert!(table.replacement_terminal);
}

#[test]
fn header_and_forwarding_scans_use_checked_owner_arithmetic() {
    let words = vec![
        word_proof().object_header(ObjectKind::Tuple, 1).unwrap(),
        word_proof().execution_storage(word_proof().nil()),
    ];
    let mut observation = ExecutionWordObservation::default();
    assert_eq!(scan_header(&words, 0, &mut observation), Ok(2));
    assert_eq!(observation.header_decodes, 1);

    assert_eq!(
        resolve_forwarding(word_proof().forwarding(7).unwrap(), 8, &mut observation,),
        Ok(56)
    );
    assert_eq!(
        resolve_forwarding(word_proof().forwarding(8).unwrap(), 8, &mut observation,),
        Err(SafeBackendError::ForwardOutsideToSpace {
            offset: 8,
            to_space_words: 8,
        })
    );
    assert_eq!(observation.forwarding_decodes, 2);
}

#[test]
fn safe_backend_words_are_exactly_one_aligned_u64() {
    assert_eq!(std::mem::size_of::<ExecutionWord>(), 8);
    assert_eq!(std::mem::align_of::<ExecutionWord>(), 8);
    assert_eq!(std::mem::size_of::<ObjectStorageWord>(), 8);
    assert_eq!(std::mem::align_of::<ObjectStorageWord>(), 8);
    let execution = word_proof().small(123).unwrap();
    assert_eq!(
        word_proof().object_bits(word_proof().execution_storage(execution)),
        word_proof().execution_bits(execution)
    );
}
