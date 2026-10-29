//! Inactive safe loader for one closed static artifact.
//!
//! ADR 0044 P1 owns the loader, and P2 consumes its unpublished draft into one
//! closed `TextArtifact`. The loader validates one complete relocatable object
//! before allocating anonymous maps, copies and relocates only the admitted
//! local x86_64 subset, seals text RX and material bytes R, and moves both maps
//! by value into the opaque artifact. Its backend-neutral descriptor records
//! only declared canonical facts; a private join compares them with immutable
//! draft facts and actual maps before the artifact exists. Private accounting
//! observes physical owners and is not artifact content identity. Nothing here
//! can publish, invoke, bind, store, or expose the text.

use std::collections::TryReserveError;
use std::fmt;
use std::mem::size_of;
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use dreamvm_native_code::{
    ArtifactDefinitionLinkage, ArtifactFunctionSymbol, ArtifactManifest, ArtifactManifestError,
    ArtifactMaterialKind, ArtifactRelocation,
    ArtifactRelocationEncoding as ManifestRelocationEncoding, ArtifactRelocationKind,
    NativeExecutionProduct, NativeFunctionIdentity, TEXT_ARTIFACT_UNAVAILABLE_COSTS, TargetSpec,
    TextArtifactCacheDisposition as TargetCacheDisposition, TextArtifactDefinition,
    TextArtifactDefinitionOrdinal, TextArtifactDescriptor, TextArtifactDescriptorError,
    TextArtifactDescriptorInput, TextArtifactLedger, TextArtifactMapKind as ArtifactMapKind,
    TextArtifactMapLedger, TextArtifactMapProtection as FinalMapProtection, TextArtifactMaterial,
    TextArtifactPipelineDisposition as PipelineDisposition,
    TextArtifactPlatformUnwindDisposition as PlatformUnwindDisposition, TextArtifactRelocation,
    TextArtifactRelocationOrdinal, TextArtifactSection, TextArtifactSectionOrdinal,
    TextArtifactSourceMapDisposition, TextArtifactUnavailableCost as UnavailableLoadCost,
};
use memmap2::{Mmap, MmapMut};
use object::read::elf::{
    FileHeader as ElfFileHeader, Rela as ElfRela, SectionHeader as ElfSectionHeader, Sym as ElfSym,
};
use object::{
    self, Object as _, ObjectSection as _, ObjectSymbol as _, RelocationEncoding, RelocationKind,
    RelocationTarget, SectionFlags, SectionIndex, SectionKind, SymbolIndex, SymbolKind,
    SymbolScope,
};
use sha2::{Digest as _, Sha256};

use crate::compiler::StaticModuleArtifact;
use crate::text_artifact_observation::{
    TextArtifactAccountingObservation, TextArtifactBudgetActuals, TextArtifactBudgetFailure,
    TextArtifactBudgetFailureStage, TextArtifactBudgetFailureWitness, TextArtifactFailureMapExtent,
    TextArtifactLoaderBudgetObservation, TextArtifactMapBudgetObservation,
    TextArtifactMetadataBudgetObservation, TextArtifactP1FailureWitness,
    TextArtifactP2FailureWitness,
};

const RELOCATION_FIELD_BYTES: usize = 4;
const ELF64_TABLE_ALIGNMENT: u64 = 8;

const UNAVAILABLE_LOAD_COSTS: [UnavailableLoadCost; TEXT_ARTIFACT_UNAVAILABLE_COSTS.len()] =
    TEXT_ARTIFACT_UNAVAILABLE_COSTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionAlignmentProblem {
    Zero,
    NotPowerOfTwo,
    ExceedsTargetPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawElfHeaderProblem {
    Identification,
    Target,
    ProgramTable,
    SectionTable,
    FileEnvelope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawElfSectionProblem {
    NullHeader,
    Name,
    UnsupportedType,
    UnsupportedFields,
    ZeroSizedAllocated,
    Contents,
    FileEnvelope,
    SymtabCardinality,
    StrtabCardinality,
    ShstrtabCardinality,
    NoteCardinality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawElfSymbolProblem {
    Table,
    Null,
    Name,
    Undefined,
    Common,
    ReservedSection,
    Ifunc,
    Visibility,
    Binding,
    Type,
    UnnamedAlias,
    UnexpectedAlias,
    ManifestShape,
    EmptyManifestRange,
    MissingManifestSymbol,
    OwnedRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawElfRelocationProblem {
    Table,
    Link,
    Source,
    Name,
    DuplicateSource,
    Type,
    Addend,
    Symbol,
    Bounds,
    Inventory,
    NotConsumed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PipelineSynchronizationFailure {
    Dependency,
    Injected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelocationTargetClass {
    LocalText,
    LocalMaterial,
    External,
    Undefined,
    Section,
    Absolute,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadStage {
    TextMapCreated,
    MaterialMapCreated,
    ActualAlignmentsValidated,
    SectionCopied(usize),
    RelocationApplied(usize),
    BeforeMaterialSeal,
    MaterialSealed,
    BeforeTextSeal,
    TextSealed,
    CacheDispositionRecorded,
    PipelineSynchronized,
    ScratchRetired,
    DraftConstructed,
}

impl fmt::Display for LoadStage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TextMapCreated => formatter.write_str("text-map-created"),
            Self::MaterialMapCreated => formatter.write_str("material-map-created"),
            Self::ActualAlignmentsValidated => formatter.write_str("actual-alignments-validated"),
            Self::SectionCopied(index) => write!(formatter, "section-copied-{index}"),
            Self::RelocationApplied(index) => write!(formatter, "relocation-applied-{index}"),
            Self::BeforeMaterialSeal => formatter.write_str("before-material-seal"),
            Self::MaterialSealed => formatter.write_str("material-sealed"),
            Self::BeforeTextSeal => formatter.write_str("before-text-seal"),
            Self::TextSealed => formatter.write_str("text-sealed"),
            Self::CacheDispositionRecorded => formatter.write_str("cache-disposition-recorded"),
            Self::PipelineSynchronized => formatter.write_str("pipeline-synchronized"),
            Self::ScratchRetired => formatter.write_str("scratch-retired"),
            Self::DraftConstructed => formatter.write_str("draft-constructed"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum SafeArtifactLoadError {
    #[error("artifact manifest does not match the supplied object: {0}")]
    Manifest(#[from] ArtifactManifestError),
    #[error("safe artifact loading is unsupported on host {architecture}-{operating_system}")]
    UnsupportedHost {
        architecture: &'static str,
        operating_system: &'static str,
    },
    #[error(
        "selected integer artifact ABI or layout commitment differs from this physical provider"
    )]
    IntegerProductCommitment,
    #[error("selected term artifact ABI or layout differs from this physical provider")]
    TermProductCommitment,
    #[error("selected transaction artifact proof, ABI or layout differs from this provider")]
    TransactionProductCommitment,
    #[error("selected canonical run proof, ABI or layout differs from this provider")]
    CanonicalRunProductCommitment,
    #[error("artifact target is not the exact baseline x86_64 Linux target")]
    UnsupportedTarget,
    #[error("artifact object cannot be parsed: {0}")]
    Object(#[from] object::Error),
    #[error("artifact object has incompatible target fields: {actual}")]
    IncompatibleObject { actual: String },
    #[error("artifact raw ELF64 header is not closed: {problem:?}")]
    RawElfHeader { problem: RawElfHeaderProblem },
    #[error("artifact raw ELF64 section {section} is not closed: {problem:?}")]
    RawElfSection {
        section: usize,
        problem: RawElfSectionProblem,
    },
    #[error("artifact raw ELF64 symbol {symbol} is not closed: {problem:?}")]
    RawElfSymbol {
        symbol: usize,
        problem: RawElfSymbolProblem,
    },
    #[error(
        "artifact raw ELF64 relocation {relocation} in section {section} is not closed: {problem:?}"
    )]
    RawElfRelocation {
        section: usize,
        relocation: usize,
        problem: RawElfRelocationProblem,
    },
    #[error("artifact section {section} does not expose ELF flags")]
    MissingElfSectionFlags { section: usize },
    #[error("artifact allocated section {section} has an empty name")]
    EmptyAllocatedSectionName { section: usize },
    #[error("artifact allocated section {section} ({name}) is writable")]
    WritableSection { section: usize, name: String },
    #[error("artifact allocated section {section} ({name}) is TLS storage")]
    TlsSection { section: usize, name: String },
    #[error("artifact allocated section {section} ({name}) is uninitialized storage")]
    BssSection { section: usize, name: String },
    #[error("artifact allocated section {section} ({name}) is unwind metadata")]
    UnwindSection { section: usize, name: String },
    #[error("artifact allocated section {section} ({name}) is unsupported even when empty")]
    UnsupportedAllocatedSection { section: usize, name: String },
    #[error("artifact allocated section {section} has zero size")]
    ZeroSizedAllocatedSection { section: usize },
    #[error("artifact allocated section {section} ({name}) has incompatible flags 0x{flags:x}")]
    IncompatibleSectionFlags {
        section: usize,
        name: String,
        flags: u64,
    },
    #[error("artifact allocated section {section} ({name}) has nonzero address {address}")]
    NonzeroSectionAddress {
        section: usize,
        name: String,
        address: u64,
    },
    #[error("artifact section {section} ({name}) alignment {alignment} is invalid: {problem:?}")]
    SectionAlignment {
        section: usize,
        name: String,
        alignment: u64,
        problem: SectionAlignmentProblem,
    },
    #[error("target page size {page_size} must be nonzero and a power of two")]
    InvalidTargetPageSize { page_size: usize },
    #[error("artifact section {section} ({name}) size or file range does not fit usize")]
    SectionExtentConversion { section: usize, name: String },
    #[error("artifact section {section} ({name}) contents do not match its declared extent")]
    SectionContentsExtent { section: usize, name: String },
    #[error("artifact {map:?} layout overflows while placing section {section}")]
    LayoutOverflow {
        map: ArtifactMapKind,
        section: usize,
    },
    #[error("artifact {map:?} page-rounded extent overflows")]
    PageRoundingOverflow { map: ArtifactMapKind },
    #[error("artifact contains named undefined symbol {symbol}")]
    UndefinedSymbol { symbol: String },
    #[error("artifact definition {definition:?} has no exact text symbol")]
    MissingDefinition { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has incompatible symbol metadata")]
    IncompatibleDefinition { definition: NativeFunctionIdentity },
    #[error("artifact material {definition:?}/{ordinal} has no exact readonly symbol")]
    MissingMaterial {
        definition: NativeFunctionIdentity,
        ordinal: u32,
    },
    #[error("artifact material {definition:?}/{ordinal} has incompatible symbol metadata")]
    IncompatibleMaterial {
        definition: NativeFunctionIdentity,
        ordinal: u32,
    },
    #[error("artifact allocated section {section} contains unexpected symbol {symbol}")]
    UnexpectedAllocatedSymbol { section: usize, symbol: String },
    #[error("artifact allocated section {section} has unowned byte range {start}..{end}")]
    UnownedAllocatedBytes {
        section: usize,
        start: usize,
        end: usize,
    },
    #[error("artifact allocated section {section} has overlapping owned byte ranges at {offset}")]
    OverlappingAllocatedBytes { section: usize, offset: usize },
    #[error("artifact allocated section {section} contains an empty owned range at {offset}")]
    EmptyOwnedRange { section: usize, offset: usize },
    #[error("artifact contains no admitted text section")]
    MissingText,
    #[error("artifact relocation source section {section} is not admitted text")]
    UnsupportedRelocationSource { section: usize },
    #[error("artifact relocation uses unsupported {class:?} target")]
    UnsupportedRelocationTarget { class: RelocationTargetClass },
    #[error(
        "artifact relocation has incompatible shape {kind:?}/{encoding:?}/{size_bits}-bit/addend={addend}/implicit={implicit_addend}"
    )]
    UnsupportedRelocationShape {
        kind: RelocationKind,
        encoding: RelocationEncoding,
        size_bits: u8,
        addend: i64,
        implicit_addend: bool,
    },
    #[error("artifact relocation at section {section} offset {offset} has no source definition")]
    UnknownRelocationSource { section: usize, offset: u64 },
    #[error(
        "artifact relocation field for {definition:?} at {offset}..{end} exceeds definition size {code_size}"
    )]
    RelocationDefinitionBounds {
        definition: NativeFunctionIdentity,
        offset: usize,
        end: usize,
        code_size: usize,
    },
    #[error(
        "artifact relocation field in section {section} at {offset}..{end} exceeds section size {section_size}"
    )]
    RelocationSectionBounds {
        section: usize,
        offset: usize,
        end: usize,
        section_size: usize,
    },
    #[error(
        "artifact relocation field at text offset {offset}..{end} exceeds text extent {text_size}"
    )]
    RelocationMapBounds {
        offset: usize,
        end: usize,
        text_size: usize,
    },
    #[error("artifact relocation displacement does not fit signed 32 bits")]
    RelocationRange,
    #[error("artifact object and manifest relocation inventories differ")]
    RelocationInventoryMismatch,
    #[error("artifact loader cannot reserve {what} scratch: {source}")]
    ScratchReservation {
        what: &'static str,
        #[source]
        source: TryReserveError,
    },
    #[error("artifact loader cannot allocate the {map:?} map: {source}")]
    MapAllocation {
        map: ArtifactMapKind,
        #[source]
        source: std::io::Error,
    },
    #[error("artifact {map:?} map base is not aligned to target page size {page_size}")]
    ActualMapAlignment {
        map: ArtifactMapKind,
        page_size: usize,
    },
    #[error(
        "artifact section {section} actual address does not satisfy requested alignment {alignment}"
    )]
    ActualSectionAlignment { section: usize, alignment: usize },
    #[error("artifact actual-address arithmetic overflowed for section {section}")]
    ActualAddressOverflow { section: usize },
    #[error("artifact section {section} copy range is outside its object or map")]
    CopyBounds { section: usize },
    #[error("artifact relocation write {relocation} is outside the text map")]
    RelocationWriteBounds { relocation: usize },
    #[error("artifact loader cannot seal the {map:?} map: {source}")]
    Protection {
        map: ArtifactMapKind,
        #[source]
        source: std::io::Error,
    },
    #[error("artifact loader dependency unwound while dropping or protecting the {map:?} map")]
    DependencyUnwind { map: ArtifactMapKind },
    #[error("artifact loader cannot synchronize the process instruction pipeline: {failure:?}")]
    PipelineSynchronization {
        failure: PipelineSynchronizationFailure,
    },
    #[error("artifact draft has an inconsistent declared descriptor: {0}")]
    Descriptor(#[from] TextArtifactDescriptorError),
    #[error("artifact descriptor does not join its immutable physical owner: {fact}")]
    PhysicalJoin { fact: &'static str },
    #[error("artifact relocation {relocation} bytes changed before the final seal")]
    SealRelocationBytes { relocation: usize },
    #[error("artifact loader injected a test failure at {stage}")]
    InjectedFailure { stage: LoadStage },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MapLayout {
    content_bytes: usize,
    logical_bytes: usize,
    mapped_bytes: usize,
    internal_padding_bytes: usize,
    tail_padding_bytes: usize,
    section_count: usize,
}

impl MapLayout {
    const fn absent() -> Self {
        Self {
            content_bytes: 0,
            logical_bytes: 0,
            mapped_bytes: 0,
            internal_padding_bytes: 0,
            tail_padding_bytes: 0,
            section_count: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SectionPlan {
    index: SectionIndex,
    map: ArtifactMapKind,
    object_offset: usize,
    size: usize,
    alignment: usize,
    map_offset: usize,
    verified_alignment: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DefinitionPlan {
    identity: NativeFunctionIdentity,
    symbol: SymbolIndex,
    section: SectionIndex,
    section_offset: usize,
    size: usize,
    map_offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MaterialPlan {
    definition: NativeFunctionIdentity,
    ordinal: u32,
    kind: ArtifactMaterialKind,
    symbol: SymbolIndex,
    section: SectionIndex,
    section_offset: usize,
    size: usize,
    map_offset: usize,
    sha256: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoverageRange {
    section: SectionIndex,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RelocationPatch {
    record: ArtifactRelocation,
    map_offset: usize,
    bytes: [u8; RELOCATION_FIELD_BYTES],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawRelocation {
    section: SectionIndex,
    source: SectionIndex,
    offset: u64,
    symbol: SymbolIndex,
    relocation_type: u32,
    addend: i64,
    consumed: bool,
}

struct RawElfClosure {
    relocations: Vec<RawRelocation>,
    validation_peak_bytes: usize,
}

impl RawElfClosure {
    fn consume_relocation(
        &mut self,
        source: SectionIndex,
        offset: u64,
        symbol: SymbolIndex,
        relocation_type: u32,
        addend: i64,
    ) -> Result<(), SafeArtifactLoadError> {
        let Some(relocation) = self.relocations.iter_mut().find(|relocation| {
            !relocation.consumed
                && relocation.source == source
                && relocation.offset == offset
                && relocation.symbol == symbol
                && relocation.relocation_type == relocation_type
                && relocation.addend == addend
        }) else {
            return Err(SafeArtifactLoadError::RawElfRelocation {
                section: source.0,
                relocation: usize::MAX,
                problem: RawElfRelocationProblem::Inventory,
            });
        };
        relocation.consumed = true;
        Ok(())
    }

    fn finish(self) -> Result<(), SafeArtifactLoadError> {
        if let Some((ordinal, relocation)) = self
            .relocations
            .iter()
            .enumerate()
            .find(|(_, relocation)| !relocation.consumed)
        {
            return Err(SafeArtifactLoadError::RawElfRelocation {
                section: relocation.section.0,
                relocation: ordinal,
                problem: RawElfRelocationProblem::NotConsumed,
            });
        }
        Ok(())
    }

    fn retained_bytes(&self) -> Option<usize> {
        size_of::<Self>().checked_add(
            self.relocations
                .capacity()
                .checked_mul(size_of::<RawRelocation>())?,
        )
    }
}

#[derive(Debug)]
struct ExpectedRawSymbol {
    name: String,
    binding: u8,
    symbol_type: u8,
    size: u64,
    map: ArtifactMapKind,
    matched: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawOwnedRange {
    section: SectionIndex,
    start: u64,
    end: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawFileRange {
    section: SectionIndex,
    start: u64,
    end: u64,
    alignment: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SectionAlignmentFact {
    section: usize,
    map: ArtifactMapKind,
    map_offset: usize,
    content_bytes: usize,
    requested: usize,
    verified: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DefinitionPlacementFact {
    identity: NativeFunctionIdentity,
    source_section: usize,
    section_relative_offset: usize,
    text_offset: usize,
    code_size: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MaterialPlacementFact {
    definition: NativeFunctionIdentity,
    ordinal: u32,
    kind: ArtifactMaterialKind,
    source_section: usize,
    section_relative_offset: usize,
    material_offset: usize,
    byte_len: usize,
    sha256: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RelocationPlacementFact {
    relocation: ArtifactRelocation,
    source_section: usize,
    section_relative_offset: usize,
    text_offset: usize,
    patched_bytes: [u8; RELOCATION_FIELD_BYTES],
}

#[derive(Debug, PartialEq, Eq)]
struct ArtifactLoadFacts {
    temporary_object_bytes: usize,
    layout_scratch_peak_bytes: usize,
    target_page_size: usize,
    text: MapLayout,
    material: MapLayout,
    map_count: usize,
    definition_count: usize,
    material_count: usize,
    relocation_count: usize,
    relocation_field_bytes: usize,
    text_protection: FinalMapProtection,
    material_protection: Option<FinalMapProtection>,
    cache: TargetCacheDisposition,
    pipeline: PipelineDisposition,
    platform_unwind: PlatformUnwindDisposition,
    unavailable_costs: [UnavailableLoadCost; UNAVAILABLE_LOAD_COSTS.len()],
    sections: Box<[SectionAlignmentFact]>,
    definitions: Box<[DefinitionPlacementFact]>,
    materials: Box<[MaterialPlacementFact]>,
    relocations: Box<[RelocationPlacementFact]>,
}

struct BuildPlan {
    sections: Vec<SectionPlan>,
    definitions: Vec<DefinitionPlan>,
    materials: Vec<MaterialPlan>,
    coverage: Vec<CoverageRange>,
    patches: Vec<RelocationPatch>,
    text: MapLayout,
    material: MapLayout,
    scratch_peak_bytes: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ArtifactAccountingSnapshot {
    load_attempts: u64,
    build_failures: u64,
    successful_loads: u64,
    drafts_constructed: u64,
    object_bytes_received: u64,
    object_bytes_retired: u64,
    scratch_owners_received: u64,
    scratch_owners_retired: u64,
    maps_created: u64,
    mapped_bytes_created: u64,
    relocation_writes: u64,
    final_owner_drops: u64,
    proven_map_drop_completions: u64,
    proven_mapped_bytes_retired: u64,
    unconfirmed_map_reclaims: u64,
    unconfirmed_mapped_bytes: u64,
    contained_dependency_unwinds: u64,
    saturated: bool,
}

impl ArtifactAccountingSnapshot {
    fn load_terminals_conserve(self) -> bool {
        if self.saturated {
            return false;
        }
        self.build_failures
            .checked_add(self.successful_loads)
            .is_some_and(|terminals| self.load_attempts == terminals)
    }

    fn final_owner_terminals_conserve(self, live_owners: u64) -> bool {
        if self.saturated {
            return false;
        }
        self.final_owner_drops
            .checked_add(live_owners)
            .is_some_and(|terminals| self.drafts_constructed == terminals)
    }

    fn map_terminals_conserve(self, live_maps: u64, live_mapped_bytes: u64) -> bool {
        if self.saturated {
            return false;
        }
        let Some(map_terminals) = self
            .proven_map_drop_completions
            .checked_add(self.unconfirmed_map_reclaims)
            .and_then(|terminals| terminals.checked_add(live_maps))
        else {
            return false;
        };
        let Some(byte_terminals) = self
            .proven_mapped_bytes_retired
            .checked_add(self.unconfirmed_mapped_bytes)
            .and_then(|terminals| terminals.checked_add(live_mapped_bytes))
        else {
            return false;
        };
        self.maps_created == map_terminals
            && self.mapped_bytes_created == byte_terminals
            && self.contained_dependency_unwinds == self.unconfirmed_map_reclaims
    }
}

#[derive(Clone, Default)]
pub(super) struct ArtifactAccountingScope {
    snapshot: Arc<Mutex<ArtifactAccountingSnapshot>>,
}

impl fmt::Debug for ArtifactAccountingScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ArtifactAccountingScope")
            .field(&self.snapshot())
            .finish()
    }
}

impl ArtifactAccountingScope {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn snapshot(&self) -> ArtifactAccountingSnapshot {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn observation(&self) -> TextArtifactAccountingObservation {
        budget_accounting_observation(self.snapshot())
    }

    fn update(&self, operation: impl FnOnce(&mut ArtifactAccountingSnapshot)) {
        operation(
            &mut self
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn record_load_attempt(&self, object_bytes: usize) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.load_attempts, 1);
            increment_counter(
                snapshot,
                |state| &mut state.object_bytes_received,
                object_bytes,
            );
        });
    }

    fn record_build_failure(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.build_failures, 1);
        });
    }

    fn record_successful_load(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.successful_loads, 1);
        });
    }

    fn record_draft_construction(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.drafts_constructed, 1);
        });
    }

    fn record_object_retirement(&self, object_bytes: usize) {
        self.update(|snapshot| {
            increment_counter(
                snapshot,
                |state| &mut state.object_bytes_retired,
                object_bytes,
            );
        });
    }

    fn record_scratch_receipt(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.scratch_owners_received, 1);
        });
    }

    fn record_scratch_retirement(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.scratch_owners_retired, 1);
        });
    }

    fn record_map_creation(&self, mapped_bytes: usize) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.maps_created, 1);
            increment_counter(
                snapshot,
                |state| &mut state.mapped_bytes_created,
                mapped_bytes,
            );
        });
    }

    fn record_relocation_write(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.relocation_writes, 1);
        });
    }

    fn record_final_owner_drop(&self) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.final_owner_drops, 1);
        });
    }

    fn record_proven_map_drop(&self, mapped_bytes: usize) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.proven_map_drop_completions, 1);
            increment_counter(
                snapshot,
                |state| &mut state.proven_mapped_bytes_retired,
                mapped_bytes,
            );
        });
    }

    fn record_unconfirmed_map_reclaim(&self, mapped_bytes: usize) {
        self.update(|snapshot| {
            increment_counter(snapshot, |state| &mut state.unconfirmed_map_reclaims, 1);
            increment_counter(
                snapshot,
                |state| &mut state.unconfirmed_mapped_bytes,
                mapped_bytes,
            );
            increment_counter(snapshot, |state| &mut state.contained_dependency_unwinds, 1);
        });
    }
}

struct TrackedScratchOwner {
    accounting: ArtifactAccountingScope,
}

impl TrackedScratchOwner {
    fn new(accounting: ArtifactAccountingScope) -> Self {
        accounting.record_scratch_receipt();
        Self { accounting }
    }
}

impl Drop for TrackedScratchOwner {
    fn drop(&mut self) {
        self.accounting.record_scratch_retirement();
    }
}

fn increment_counter(
    snapshot: &mut ArtifactAccountingSnapshot,
    counter: for<'a> fn(&'a mut ArtifactAccountingSnapshot) -> &'a mut u64,
    amount: usize,
) {
    let saturated = saturating_increment(counter(snapshot), amount);
    snapshot.saturated |= saturated;
}

fn saturating_increment(value: &mut u64, amount: usize) -> bool {
    let Ok(amount) = u64::try_from(amount) else {
        *value = u64::MAX;
        return true;
    };
    let Some(next) = value.checked_add(amount) else {
        *value = u64::MAX;
        return true;
    };
    *value = next;
    false
}

struct LoadAttempt {
    accounting: ArtifactAccountingScope,
    succeeded: bool,
}

impl LoadAttempt {
    fn begin(accounting: ArtifactAccountingScope, object_bytes: usize) -> Self {
        accounting.record_load_attempt(object_bytes);
        Self {
            accounting,
            succeeded: false,
        }
    }

    fn succeed(&mut self, facts: &ArtifactLoadFacts) {
        debug_assert_eq!(
            facts.map_count,
            usize::from(facts.material.logical_bytes != 0) + 1
        );
        self.accounting.record_successful_load();
        self.succeeded = true;
    }
}

impl Drop for LoadAttempt {
    fn drop(&mut self) {
        if !self.succeeded {
            self.accounting.record_build_failure();
        }
    }
}

struct TemporaryObject {
    accounting: ArtifactAccountingScope,
    bytes: Vec<u8>,
}

impl TemporaryObject {
    fn new(accounting: ArtifactAccountingScope, bytes: Vec<u8>) -> Self {
        Self { accounting, bytes }
    }
}

impl Deref for TemporaryObject {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.bytes
    }
}

impl Drop for TemporaryObject {
    fn drop(&mut self) {
        self.accounting.record_object_retirement(self.bytes.len());
    }
}

struct TrackedMap<T> {
    accounting: ArtifactAccountingScope,
    map: Option<T>,
    kind: ArtifactMapKind,
    mapped_bytes: usize,
}

impl<T> TrackedMap<T> {
    fn new(
        accounting: ArtifactAccountingScope,
        map: T,
        kind: ArtifactMapKind,
        mapped_bytes: usize,
    ) -> Self {
        accounting.record_map_creation(mapped_bytes);
        Self {
            accounting,
            map: Some(map),
            kind,
            mapped_bytes,
        }
    }
}

impl<T: Deref<Target = [u8]>> TrackedMap<T> {
    fn bytes(&self) -> &[u8] {
        self.map.as_deref().expect("tracked map remains present")
    }

    fn base(&self) -> usize {
        self.bytes().as_ptr() as usize
    }

    fn observation(&self, protection: ObservedProtection) -> MappingObservation {
        MappingObservation {
            kind: self.kind,
            base: self.base(),
            logical_bytes: self.bytes().len(),
            mapped_bytes: self.mapped_bytes,
            protection,
        }
    }
}

impl<T: DerefMut<Target = [u8]> + Deref<Target = [u8]>> TrackedMap<T> {
    fn bytes_mut(&mut self) -> &mut [u8] {
        self.map
            .as_deref_mut()
            .expect("tracked map remains present")
    }
}

impl TrackedMap<MmapMut> {
    fn seal_read_only(self) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
        transition_map(self, MmapMut::make_read_only)
    }

    fn seal_read_execute(self) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
        transition_map(self, MmapMut::make_exec)
    }
}

fn transition_map(
    mut tracked: TrackedMap<MmapMut>,
    transition: impl FnOnce(MmapMut) -> std::io::Result<Mmap>,
) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
    let accounting = tracked.accounting.clone();
    let map = tracked.map.take().expect("tracked map remains present");
    let kind = tracked.kind;
    let mapped_bytes = tracked.mapped_bytes;
    match catch_unwind(AssertUnwindSafe(|| transition(map))) {
        Ok(Ok(map)) => Ok(TrackedMap {
            accounting,
            map: Some(map),
            kind,
            mapped_bytes,
        }),
        Ok(Err(source)) => {
            accounting.record_proven_map_drop(mapped_bytes);
            Err(SafeArtifactLoadError::Protection { map: kind, source })
        }
        Err(_) => {
            // The catch boundary proves only that the dependency unwound. It
            // cannot prove where the dependency panicked relative to munmap.
            accounting.record_unconfirmed_map_reclaim(mapped_bytes);
            Err(SafeArtifactLoadError::DependencyUnwind { map: kind })
        }
    }
}

impl<T> Drop for TrackedMap<T> {
    fn drop(&mut self) {
        let Some(map) = self.map.take() else {
            return;
        };
        if catch_unwind(AssertUnwindSafe(|| drop(map))).is_ok() {
            self.accounting.record_proven_map_drop(self.mapped_bytes);
        } else {
            self.accounting
                .record_unconfirmed_map_reclaim(self.mapped_bytes);
        }
    }
}

struct UnpublishedArtifactDraft {
    manifest: ArtifactManifest,
    facts: ArtifactLoadFacts,
    text: TrackedMap<Mmap>,
    material: Option<TrackedMap<Mmap>>,
    final_owner: FinalOwnerTerminal,
}

impl fmt::Debug for UnpublishedArtifactDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UnpublishedArtifactDraft")
            .field("artifact", &self.manifest.artifact())
            .field("facts", &self.facts)
            .finish_non_exhaustive()
    }
}

struct FinalOwnerTerminal {
    accounting: ArtifactAccountingScope,
}

impl Drop for FinalOwnerTerminal {
    fn drop(&mut self) {
        self.accounting.record_final_owner_drop();
    }
}

/// Private physical owner of one pointer-free sealed value and its maps.
///
/// The type is deliberately absent from the crate's public API, so external
/// code cannot construct it or ask it for an address or executable view.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::TextArtifact;
/// ```
///
/// Its owner is move-only. Only an outer `Arc` used inside this private module
/// may be cloned.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::TextArtifact;
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<TextArtifact>();
/// ```
pub(super) struct TextArtifact {
    descriptor: TextArtifactDescriptor,
    #[cfg(feature = "canonical-run-jit")]
    canonical_run_commitment: Option<(
        dreamvm_native_code::ArtifactKeyDigest,
        dreamvm_native_code::Fingerprint,
    )>,
    #[cfg(feature = "scoped-transaction-jit")]
    transaction_commitment: Option<(
        dreamvm_native_code::ArtifactKeyDigest,
        dreamvm_native_code::Fingerprint,
    )>,
    machine_child_commitment: Option<(
        dreamvm_native_code::ArtifactKeyDigest,
        dreamvm_native_code::Fingerprint,
    )>,
    text: TrackedMap<Mmap>,
    material: Option<TrackedMap<Mmap>>,
    final_owner: FinalOwnerTerminal,
    #[cfg(feature = "scoped-term-control-jit")]
    term_commitment: Option<(
        dreamvm_native_code::Fingerprint,
        dreamvm_native_code::Fingerprint,
    )>,
}

#[cfg(feature = "execution-word-jit")]
pub(crate) struct QualifiedIntegerBody<'text>(&'text [u8]);

#[cfg(feature = "execution-word-jit")]
impl QualifiedIntegerBody<'_> {
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

#[cfg(feature = "execution-word-jit")]
impl TextArtifact {
    // Borrow the exact sealed selected entry extent. This is private backend
    // text, not an invocation grant; the caller still needs its binding/loan.
    pub(super) fn integer_entry_bytes(
        &self,
        identity: dreamvm_native_code::NativeFunctionIdentity,
    ) -> Option<&[u8]> {
        self.integer_definition_bytes(
            identity,
            dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerEntry,
        )
    }

    // Only the sealed artifact can lend its internal body. A raw text slice
    // cannot construct the target of a generated private call.
    pub(super) fn integer_body(
        &self,
        identity: dreamvm_native_code::NativeFunctionIdentity,
    ) -> Option<QualifiedIntegerBody<'_>> {
        let bytes = self.integer_definition_bytes(
            identity,
            dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerBody,
        )?;
        Some(QualifiedIntegerBody(bytes))
    }

    fn integer_definition_bytes(
        &self,
        identity: dreamvm_native_code::NativeFunctionIdentity,
        role: dreamvm_native_code::NativeFunctionRole,
    ) -> Option<&[u8]> {
        if self.descriptor.product()
            != crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT
            || identity.role() != role
        {
            return None;
        }
        if self
            .machine_child_commitment
            .as_ref()
            .is_none_or(|(key, _)| *key != text_artifact_digest(self))
        {
            return None;
        }
        let definition = self
            .descriptor
            .definitions()
            .iter()
            .find(|definition| definition.identity() == identity)?;
        if definition.entry_ordinal().is_some()
            != (role == dreamvm_native_code::NativeFunctionRole::ExecutionWordIntegerEntry)
        {
            return None;
        }
        let start = usize::try_from(definition.text_offset()).ok()?;
        let length = usize::try_from(definition.code_size()).ok()?;
        if length == 0 {
            return None;
        }
        self.text.bytes().get(start..start.checked_add(length)?)
    }
}

#[cfg(feature = "canonical-run-jit")]
pub(crate) struct QualifiedCanonicalRunExtent {
    commitment: (
        dreamvm_native_code::ArtifactKeyDigest,
        dreamvm_native_code::Fingerprint,
    ),
    range: std::ops::Range<usize>,
}

#[cfg(feature = "canonical-run-jit")]
pub(crate) struct QualifiedCanonicalRunEntry<'text>(&'text [u8]);

#[cfg(feature = "canonical-run-jit")]
impl QualifiedCanonicalRunEntry<'_> {
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

#[cfg(feature = "canonical-run-jit")]
impl TextArtifact {
    pub(super) fn qualify_canonical_run_extent(
        &self,
        plan: &dreamvm_native_statepoint::TransactionPlan,
        sources: &[crate::execution_word_lowering::canonical_run_control::CanonicalRunSource],
    ) -> Option<QualifiedCanonicalRunExtent> {
        use dreamvm_native_code::{
            NativeFunctionIdentity, NativeFunctionRole, PersistentArtifactKey,
        };
        if self.descriptor.product() != NativeExecutionProduct::CanonicalRunAbi36
            || self
                .canonical_run_commitment
                .as_ref()
                .is_none_or(|(key, _)| *key != text_artifact_digest(self))
        {
            return None;
        }
        let key = PersistentArtifactKey::decode_canonical(self.descriptor.canonical_key()).ok()?;
        if key.canonical_run_fingerprints().ok()? != (
            crate::execution_word_lowering::canonical_run_control::source_fingerprint(plan, sources),
            crate::execution_word_lowering::canonical_run_entry_adapter::canonical_run_provider_layout_fingerprint(),
        ) { return None; }
        let identity = NativeFunctionIdentity::new(
            plan.execution().source.entry.0,
            NativeFunctionRole::CanonicalRunEntry,
        );
        let definition = self
            .descriptor
            .definitions()
            .iter()
            .find(|definition| definition.identity() == identity)?;
        definition.entry_ordinal()?;
        let start = usize::try_from(definition.text_offset()).ok()?;
        let length = usize::try_from(definition.code_size()).ok()?;
        if length == 0 {
            return None;
        }
        let range = start..start.checked_add(length)?;
        self.text.bytes().get(range.clone())?;
        Some(QualifiedCanonicalRunExtent {
            commitment: self.canonical_run_commitment?,
            range,
        })
    }

    pub(super) fn canonical_run_entry(
        &self,
        extent: &QualifiedCanonicalRunExtent,
    ) -> Option<QualifiedCanonicalRunEntry<'_>> {
        if self.canonical_run_commitment != Some(extent.commitment) {
            return None;
        }
        self.text
            .bytes()
            .get(extent.range.clone())
            .map(QualifiedCanonicalRunEntry)
    }
}

#[cfg(feature = "scoped-transaction-jit")]
pub(crate) struct QualifiedTransactionEntry<'text>(&'text [u8]);

#[cfg(feature = "scoped-transaction-jit")]
impl QualifiedTransactionEntry<'_> {
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

#[cfg(feature = "scoped-transaction-jit")]
impl TextArtifact {
    /// Qualify the immutable entry extent against the exact producer packet once.
    pub(super) fn qualify_transaction_extent(
        &self,
        plan: &dreamvm_native_statepoint::TransactionPlan,
        costs: &crate::execution_word_lowering::transaction_control::TransactionSourceCosts,
    ) -> Option<std::ops::Range<usize>> {
        use dreamvm_native_code::{
            NativeExecutionProduct, NativeFunctionIdentity, NativeFunctionRole,
            PersistentArtifactKey,
        };
        if self.descriptor.product() != NativeExecutionProduct::ScopedTransactionAbi35
            || self
                .transaction_commitment
                .as_ref()
                .is_none_or(|(key, _)| *key != text_artifact_digest(self))
        {
            return None;
        }
        let key = PersistentArtifactKey::decode_canonical(self.descriptor.canonical_key()).ok()?;
        if key.scoped_transaction_fingerprints().ok()? != (
            costs.fingerprint(plan),
            crate::execution_word_lowering::transaction_entry_adapter::transaction_provider_layout_fingerprint(),
        ) { return None; }
        let identity = NativeFunctionIdentity::new(
            plan.execution().source.entry.0,
            NativeFunctionRole::ScopedTransactionEntry,
        );
        let definition = self
            .descriptor
            .definitions()
            .iter()
            .find(|definition| definition.identity() == identity)?;
        definition.entry_ordinal()?;
        let start = usize::try_from(definition.text_offset()).ok()?;
        let length = usize::try_from(definition.code_size()).ok()?;
        if length == 0 {
            return None;
        }
        let range = start..start.checked_add(length)?;
        self.text.bytes().get(range.clone())?;
        Some(range)
    }

    /// Lend an extent retained by the same sealed artifact owner.
    pub(super) fn transaction_entry(
        &self,
        extent: std::ops::Range<usize>,
    ) -> Option<QualifiedTransactionEntry<'_>> {
        self.text.bytes().get(extent).map(QualifiedTransactionEntry)
    }
}

#[cfg(feature = "scoped-term-control-jit")]
impl TextArtifact {
    pub(super) fn qualified_term_entry(
        &self,
        packet: &dreamvm_native_statepoint::TermControlPlan,
    ) -> Option<&[u8]> {
        let (plan, layout) = self.term_commitment?;
        if plan != dreamvm_native_code::Fingerprint::new(*packet.fingerprint())
            || layout != crate::execution_word_lowering::term_entry_adapter::term_provider_layout_fingerprint()
        { return None; }
        self.term_entry_bytes(dreamvm_native_code::NativeFunctionIdentity::new(
            packet.execution().source.entry.0,
            dreamvm_native_code::NativeFunctionRole::ScopedTermControlEntry,
        ))
    }

    pub(super) fn term_entry_bytes(
        &self,
        identity: dreamvm_native_code::NativeFunctionIdentity,
    ) -> Option<&[u8]> {
        if self.descriptor.product()
            != dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30
            || identity.role() != dreamvm_native_code::NativeFunctionRole::ScopedTermControlEntry
        {
            return None;
        }
        let definition = self
            .descriptor
            .definitions()
            .iter()
            .find(|definition| definition.identity() == identity)?;
        let start = usize::try_from(definition.text_offset()).ok()?;
        let length = usize::try_from(definition.code_size()).ok()?;
        if length == 0 {
            return None;
        }
        self.text.bytes().get(start..start.checked_add(length)?)
    }
}

impl fmt::Debug for TextArtifact {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TextArtifact")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

struct TextArtifactDescriptorParts {
    input: TextArtifactDescriptorInput,
    ledger: TextArtifactLedger,
    sections: Vec<TextArtifactSection>,
    definitions: Vec<TextArtifactDefinition>,
    materials: Vec<TextArtifactMaterial>,
    relocations: Vec<TextArtifactRelocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObservedProtection {
    Writable,
    ReadOnly,
    Executable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MappingObservation {
    kind: ArtifactMapKind,
    base: usize,
    logical_bytes: usize,
    mapped_bytes: usize,
    protection: ObservedProtection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LoadObservation {
    text: Option<MappingObservation>,
    material: Option<MappingObservation>,
}

impl LoadObservation {
    const fn empty() -> Self {
        Self {
            text: None,
            material: None,
        }
    }
}

fn unsupported_host() -> SafeArtifactLoadError {
    SafeArtifactLoadError::UnsupportedHost {
        architecture: std::env::consts::ARCH,
        operating_system: std::env::consts::OS,
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn ensure_supported_host() -> Result<(), SafeArtifactLoadError> {
    Ok(())
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux", not(miri))))]
fn ensure_supported_host() -> Result<(), SafeArtifactLoadError> {
    Err(unsupported_host())
}

#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn synchronize_production_pipeline() -> Result<(), SafeArtifactLoadError> {
    wasmtime_jit_icache_coherence::pipeline_flush_mt().map_err(|_| {
        SafeArtifactLoadError::PipelineSynchronization {
            failure: PipelineSynchronizationFailure::Dependency,
        }
    })
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux", not(miri))))]
fn synchronize_production_pipeline() -> Result<(), SafeArtifactLoadError> {
    Err(unsupported_host())
}

trait LoaderHooks {
    fn accounting_scope(&self) -> &ArtifactAccountingScope;

    fn target_page_size(&self) -> usize;

    fn actual_alignments_validated(
        &self,
        _text: MappingObservation,
        _material: Option<MappingObservation>,
        _sections: &[SectionPlan],
        _page_size: usize,
    ) -> Result<(), SafeArtifactLoadError> {
        Ok(())
    }

    fn checkpoint(
        &self,
        _stage: LoadStage,
        _observation: LoadObservation,
    ) -> Result<(), SafeArtifactLoadError> {
        Ok(())
    }

    fn relocation_applied(&self) {
        self.accounting_scope().record_relocation_write();
    }

    fn synchronize_pipeline(&self) -> Result<(), SafeArtifactLoadError> {
        synchronize_production_pipeline()
    }

    fn seal_material(
        &self,
        map: TrackedMap<MmapMut>,
    ) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
        map.seal_read_only()
    }

    fn seal_text(
        &self,
        map: TrackedMap<MmapMut>,
    ) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
        map.seal_read_execute()
    }

    fn create_map(
        &self,
        kind: ArtifactMapKind,
        layout: MapLayout,
    ) -> Result<TrackedMap<MmapMut>, SafeArtifactLoadError> {
        create_map(self.accounting_scope(), kind, layout)
    }
}

struct ProductionHooks<'a> {
    accounting: &'a ArtifactAccountingScope,
}

struct BudgetP1WitnessScope {
    witness: Mutex<TextArtifactP1FailureWitness>,
}

impl BudgetP1WitnessScope {
    fn new(object_bytes: usize) -> Self {
        Self {
            witness: Mutex::new(TextArtifactP1FailureWitness {
                object_bytes: object_bytes as u64,
                text: None,
                material: None,
                applied_relocation_count: 0,
            }),
        }
    }

    fn update(&self, update: impl FnOnce(&mut TextArtifactP1FailureWitness)) {
        let mut witness = self
            .witness
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        update(&mut witness);
    }

    fn record_map(&self, kind: ArtifactMapKind, layout: MapLayout) {
        self.update(|witness| {
            let extent = budget_failure_map_extent(layout);
            match kind {
                ArtifactMapKind::Text => witness.text = Some(extent),
                ArtifactMapKind::Material => witness.material = Some(extent),
            }
        });
    }

    fn record_relocation(&self) {
        self.update(|witness| {
            witness.applied_relocation_count = witness.applied_relocation_count.saturating_add(1);
        });
    }

    fn snapshot(&self) -> TextArtifactP1FailureWitness {
        *self
            .witness
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct BudgetHooks<'a> {
    accounting: &'a ArtifactAccountingScope,
    p1_witness: &'a BudgetP1WitnessScope,
    #[cfg(test)]
    fail_stage: Option<LoadStage>,
}

impl LoaderHooks for BudgetHooks<'_> {
    fn accounting_scope(&self) -> &ArtifactAccountingScope {
        self.accounting
    }

    fn target_page_size(&self) -> usize {
        page_size::get()
    }

    fn checkpoint(
        &self,
        stage: LoadStage,
        _observation: LoadObservation,
    ) -> Result<(), SafeArtifactLoadError> {
        #[cfg(test)]
        if self.fail_stage == Some(stage) {
            return Err(SafeArtifactLoadError::InjectedFailure { stage });
        }
        let _ = stage;
        Ok(())
    }

    fn relocation_applied(&self) {
        self.accounting.record_relocation_write();
        self.p1_witness.record_relocation();
    }

    fn create_map(
        &self,
        kind: ArtifactMapKind,
        layout: MapLayout,
    ) -> Result<TrackedMap<MmapMut>, SafeArtifactLoadError> {
        let map = create_map(self.accounting, kind, layout)?;
        self.p1_witness.record_map(kind, layout);
        Ok(map)
    }
}

impl LoaderHooks for ProductionHooks<'_> {
    fn accounting_scope(&self) -> &ArtifactAccountingScope {
        self.accounting
    }

    fn target_page_size(&self) -> usize {
        page_size::get()
    }
}

fn writable_observation(
    text: Option<&TrackedMap<MmapMut>>,
    material: Option<&TrackedMap<MmapMut>>,
) -> LoadObservation {
    LoadObservation {
        text: text.map(|map| map.observation(ObservedProtection::Writable)),
        material: material.map(|map| map.observation(ObservedProtection::Writable)),
    }
}

fn material_sealed_observation(
    text: &TrackedMap<MmapMut>,
    material: Option<&TrackedMap<Mmap>>,
) -> LoadObservation {
    LoadObservation {
        text: Some(text.observation(ObservedProtection::Writable)),
        material: material.map(|map| map.observation(ObservedProtection::ReadOnly)),
    }
}

fn sealed_observation(
    text: &TrackedMap<Mmap>,
    material: Option<&TrackedMap<Mmap>>,
) -> LoadObservation {
    LoadObservation {
        text: Some(text.observation(ObservedProtection::Executable)),
        material: material.map(|map| map.observation(ObservedProtection::ReadOnly)),
    }
}

fn reserve_exact<T>(
    values: &mut Vec<T>,
    additional: usize,
    what: &'static str,
) -> Result<(), SafeArtifactLoadError> {
    values
        .try_reserve_exact(additional)
        .map_err(|source| SafeArtifactLoadError::ScratchReservation { what, source })
}

fn checked_align_up(value: usize, alignment: usize) -> Option<usize> {
    debug_assert!(alignment.is_power_of_two());
    value
        .checked_add(alignment.checked_sub(1)?)
        .map(|end| end & !(alignment - 1))
}

fn is_elf_allocated(flags: SectionFlags) -> Result<bool, ()> {
    match flags {
        SectionFlags::Elf { sh_flags } => Ok(sh_flags & u64::from(object::elf::SHF_ALLOC) != 0),
        _ => Err(()),
    }
}

fn classify_allocated_section(
    section: usize,
    name: &str,
    kind: SectionKind,
    flags: u64,
) -> Result<ArtifactMapKind, SafeArtifactLoadError> {
    if flags & u64::from(object::elf::SHF_WRITE) != 0 {
        return Err(SafeArtifactLoadError::WritableSection {
            section,
            name: name.to_owned(),
        });
    }
    if flags & u64::from(object::elf::SHF_TLS) != 0
        || matches!(
            kind,
            SectionKind::Tls | SectionKind::UninitializedTls | SectionKind::TlsVariables
        )
    {
        return Err(SafeArtifactLoadError::TlsSection {
            section,
            name: name.to_owned(),
        });
    }
    if matches!(
        kind,
        SectionKind::UninitializedData | SectionKind::UninitializedTls
    ) {
        return Err(SafeArtifactLoadError::BssSection {
            section,
            name: name.to_owned(),
        });
    }
    if matches!(kind, SectionKind::Elf(object::elf::SHT_X86_64_UNWIND))
        || matches!(name, ".eh_frame" | ".eh_frame_hdr")
    {
        return Err(SafeArtifactLoadError::UnwindSection {
            section,
            name: name.to_owned(),
        });
    }

    let expected = if name.starts_with(".text") && kind == SectionKind::Text {
        Some((
            ArtifactMapKind::Text,
            u64::from(object::elf::SHF_ALLOC | object::elf::SHF_EXECINSTR),
        ))
    } else if name.starts_with(".rodata") && kind == SectionKind::ReadOnlyData {
        Some((ArtifactMapKind::Material, u64::from(object::elf::SHF_ALLOC)))
    } else {
        None
    };
    let Some((map, expected_flags)) = expected else {
        return Err(SafeArtifactLoadError::UnsupportedAllocatedSection {
            section,
            name: name.to_owned(),
        });
    };
    if flags != expected_flags {
        return Err(SafeArtifactLoadError::IncompatibleSectionFlags {
            section,
            name: name.to_owned(),
            flags,
        });
    }
    Ok(map)
}

fn validate_section_alignment(
    section: usize,
    name: &str,
    alignment: u64,
    page_size: usize,
) -> Result<usize, SafeArtifactLoadError> {
    let problem = if alignment == 0 {
        Some(SectionAlignmentProblem::Zero)
    } else if !alignment.is_power_of_two() {
        Some(SectionAlignmentProblem::NotPowerOfTwo)
    } else if alignment > page_size as u64 {
        Some(SectionAlignmentProblem::ExceedsTargetPage)
    } else {
        None
    };
    if let Some(problem) = problem {
        return Err(SafeArtifactLoadError::SectionAlignment {
            section,
            name: name.to_owned(),
            alignment,
            problem,
        });
    }
    usize::try_from(alignment).map_err(|_| SafeArtifactLoadError::SectionExtentConversion {
        section,
        name: name.to_owned(),
    })
}

fn validate_target_page_size(page_size: usize) -> Result<(), SafeArtifactLoadError> {
    if page_size == 0 || !page_size.is_power_of_two() {
        return Err(SafeArtifactLoadError::InvalidTargetPageSize { page_size });
    }
    Ok(())
}

fn layout_sections(
    sections: &mut [SectionPlan],
    map: ArtifactMapKind,
    page_size: usize,
) -> Result<MapLayout, SafeArtifactLoadError> {
    let mut layout = MapLayout::absent();
    for section in sections.iter_mut().filter(|section| section.map == map) {
        let offset = checked_align_up(layout.logical_bytes, section.alignment).ok_or(
            SafeArtifactLoadError::LayoutOverflow {
                map,
                section: section.index.0,
            },
        )?;
        let padding = offset.checked_sub(layout.logical_bytes).ok_or(
            SafeArtifactLoadError::LayoutOverflow {
                map,
                section: section.index.0,
            },
        )?;
        let end =
            offset
                .checked_add(section.size)
                .ok_or(SafeArtifactLoadError::LayoutOverflow {
                    map,
                    section: section.index.0,
                })?;
        layout.content_bytes = layout.content_bytes.checked_add(section.size).ok_or(
            SafeArtifactLoadError::LayoutOverflow {
                map,
                section: section.index.0,
            },
        )?;
        layout.internal_padding_bytes = layout.internal_padding_bytes.checked_add(padding).ok_or(
            SafeArtifactLoadError::LayoutOverflow {
                map,
                section: section.index.0,
            },
        )?;
        layout.section_count =
            layout
                .section_count
                .checked_add(1)
                .ok_or(SafeArtifactLoadError::LayoutOverflow {
                    map,
                    section: section.index.0,
                })?;
        layout.logical_bytes = end;
        section.map_offset = offset;
    }

    if layout.logical_bytes != 0 {
        layout.mapped_bytes = checked_align_up(layout.logical_bytes, page_size)
            .ok_or(SafeArtifactLoadError::PageRoundingOverflow { map })?;
        layout.tail_padding_bytes = layout
            .mapped_bytes
            .checked_sub(layout.logical_bytes)
            .ok_or(SafeArtifactLoadError::PageRoundingOverflow { map })?;
    }
    Ok(layout)
}

fn section_by_index(sections: &[SectionPlan], index: SectionIndex) -> Option<&SectionPlan> {
    sections.iter().find(|section| section.index == index)
}

fn checked_symbol_offset(
    section: &SectionPlan,
    section_address: u64,
    symbol_address: u64,
    symbol_size: u64,
) -> Option<(usize, usize)> {
    let offset = symbol_address.checked_sub(section_address)?;
    let offset = usize::try_from(offset).ok()?;
    let size = usize::try_from(symbol_size).ok()?;
    let end = offset.checked_add(size)?;
    (end <= section.size).then_some((offset, size))
}

fn expected_definition_linkage(
    linkage: ArtifactDefinitionLinkage,
    scope: SymbolScope,
    global: bool,
    local: bool,
) -> bool {
    match linkage {
        ArtifactDefinitionLinkage::CatalogEntry => scope == SymbolScope::Dynamic && global,
        ArtifactDefinitionLinkage::InternalBody => scope == SymbolScope::Compilation && local,
    }
}

fn validate_coverage(
    sections: &[SectionPlan],
    coverage: &mut [CoverageRange],
) -> Result<(), SafeArtifactLoadError> {
    coverage.sort_unstable_by_key(|range| (range.section.0, range.start, range.end));
    let mut range_index = 0;
    for section in sections {
        if section.size == 0 {
            return Err(SafeArtifactLoadError::ZeroSizedAllocatedSection {
                section: section.index.0,
            });
        }
        let mut cursor = 0;
        while range_index < coverage.len() && coverage[range_index].section.0 < section.index.0 {
            range_index += 1;
        }
        while range_index < coverage.len() && coverage[range_index].section == section.index {
            let range = coverage[range_index];
            if range.end <= range.start {
                return Err(SafeArtifactLoadError::EmptyOwnedRange {
                    section: section.index.0,
                    offset: range.start,
                });
            }
            if range.start > cursor {
                return Err(SafeArtifactLoadError::UnownedAllocatedBytes {
                    section: section.index.0,
                    start: cursor,
                    end: range.start,
                });
            }
            if range.start < cursor {
                return Err(SafeArtifactLoadError::OverlappingAllocatedBytes {
                    section: section.index.0,
                    offset: range.start,
                });
            }
            cursor = range.end;
            range_index += 1;
        }
        if cursor != section.size {
            return Err(SafeArtifactLoadError::UnownedAllocatedBytes {
                section: section.index.0,
                start: cursor,
                end: section.size,
            });
        }
    }
    Ok(())
}

fn validate_relocation_shape(
    kind: RelocationKind,
    encoding: RelocationEncoding,
    size_bits: u8,
    addend: i64,
    implicit_addend: bool,
) -> Result<(), SafeArtifactLoadError> {
    if kind != RelocationKind::PltRelative
        || encoding != RelocationEncoding::X86Branch
        || size_bits != 32
        || addend != -4
        || implicit_addend
    {
        return Err(SafeArtifactLoadError::UnsupportedRelocationShape {
            kind,
            encoding,
            size_bits,
            addend,
            implicit_addend,
        });
    }
    Ok(())
}

fn validate_relocation_target(class: RelocationTargetClass) -> Result<(), SafeArtifactLoadError> {
    if class != RelocationTargetClass::LocalText {
        return Err(SafeArtifactLoadError::UnsupportedRelocationTarget { class });
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct RelocationBoundsInput {
    definition: NativeFunctionIdentity,
    definition_offset: usize,
    code_size: usize,
    section: usize,
    section_offset: usize,
    section_size: usize,
    map_offset: usize,
    text_size: usize,
    target_map_offset: usize,
    addend: i64,
}

fn plan_relocation_bounds(
    input: RelocationBoundsInput,
) -> Result<(usize, [u8; RELOCATION_FIELD_BYTES]), SafeArtifactLoadError> {
    let definition_end = input
        .definition_offset
        .checked_add(RELOCATION_FIELD_BYTES)
        .ok_or(SafeArtifactLoadError::RelocationDefinitionBounds {
            definition: input.definition,
            offset: input.definition_offset,
            end: usize::MAX,
            code_size: input.code_size,
        })?;
    if definition_end > input.code_size {
        return Err(SafeArtifactLoadError::RelocationDefinitionBounds {
            definition: input.definition,
            offset: input.definition_offset,
            end: definition_end,
            code_size: input.code_size,
        });
    }

    let section_end = input
        .section_offset
        .checked_add(RELOCATION_FIELD_BYTES)
        .ok_or(SafeArtifactLoadError::RelocationSectionBounds {
            section: input.section,
            offset: input.section_offset,
            end: usize::MAX,
            section_size: input.section_size,
        })?;
    if section_end > input.section_size {
        return Err(SafeArtifactLoadError::RelocationSectionBounds {
            section: input.section,
            offset: input.section_offset,
            end: section_end,
            section_size: input.section_size,
        });
    }

    let map_offset = input.map_offset.checked_add(input.section_offset).ok_or(
        SafeArtifactLoadError::RelocationMapBounds {
            offset: usize::MAX,
            end: usize::MAX,
            text_size: input.text_size,
        },
    )?;
    let map_end = map_offset.checked_add(RELOCATION_FIELD_BYTES).ok_or(
        SafeArtifactLoadError::RelocationMapBounds {
            offset: map_offset,
            end: usize::MAX,
            text_size: input.text_size,
        },
    )?;
    if map_end > input.text_size {
        return Err(SafeArtifactLoadError::RelocationMapBounds {
            offset: map_offset,
            end: map_end,
            text_size: input.text_size,
        });
    }

    let source = i128::try_from(map_offset).map_err(|_| SafeArtifactLoadError::RelocationRange)?;
    let target = i128::try_from(input.target_map_offset)
        .map_err(|_| SafeArtifactLoadError::RelocationRange)?;
    let delta = target
        .checked_add(i128::from(input.addend))
        .and_then(|value| value.checked_sub(source))
        .ok_or(SafeArtifactLoadError::RelocationRange)?;
    let displacement = i32::try_from(delta).map_err(|_| SafeArtifactLoadError::RelocationRange)?;
    Ok((map_offset, displacement.to_le_bytes()))
}

fn scratch_bytes(plan: &BuildPlan, transient_symbol_bytes: usize) -> Option<usize> {
    let mut bytes = size_of::<BuildPlan>();
    for (capacity, element) in [
        (plan.sections.capacity(), size_of::<SectionPlan>()),
        (plan.definitions.capacity(), size_of::<DefinitionPlan>()),
        (plan.materials.capacity(), size_of::<MaterialPlan>()),
        (plan.coverage.capacity(), size_of::<CoverageRange>()),
        (plan.patches.capacity(), size_of::<RelocationPatch>()),
    ] {
        bytes = bytes.checked_add(capacity.checked_mul(element)?)?;
    }
    bytes.checked_add(transient_symbol_bytes)
}

type RawElfHeader = object::elf::FileHeader64<object::Endianness>;

fn checked_align_up_u64(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return None;
    }
    value
        .checked_add(alignment.checked_sub(1)?)
        .map(|end| end & !(alignment - 1))
}

fn raw_header_error(problem: RawElfHeaderProblem) -> SafeArtifactLoadError {
    SafeArtifactLoadError::RawElfHeader { problem }
}

fn raw_section_error(section: usize, problem: RawElfSectionProblem) -> SafeArtifactLoadError {
    SafeArtifactLoadError::RawElfSection { section, problem }
}

fn raw_symbol_error(symbol: usize, problem: RawElfSymbolProblem) -> SafeArtifactLoadError {
    SafeArtifactLoadError::RawElfSymbol { symbol, problem }
}

fn raw_relocation_error(
    section: usize,
    relocation: usize,
    problem: RawElfRelocationProblem,
) -> SafeArtifactLoadError {
    SafeArtifactLoadError::RawElfRelocation {
        section,
        relocation,
        problem,
    }
}

fn raw_null_section_is_exact(
    section: &object::elf::SectionHeader64<object::Endianness>,
    endian: object::Endianness,
) -> bool {
    section.sh_name(endian) == 0
        && section.sh_type(endian) == object::elf::SHT_NULL
        && Into::<u64>::into(section.sh_flags(endian)) == 0
        && Into::<u64>::into(section.sh_addr(endian)) == 0
        && Into::<u64>::into(section.sh_offset(endian)) == 0
        && Into::<u64>::into(section.sh_size(endian)) == 0
        && section.sh_link(endian) == 0
        && section.sh_info(endian) == 0
        && Into::<u64>::into(section.sh_addralign(endian)) == 0
        && Into::<u64>::into(section.sh_entsize(endian)) == 0
}

fn expected_raw_symbols(
    manifest: &ArtifactManifest,
) -> Result<Vec<ExpectedRawSymbol>, SafeArtifactLoadError> {
    let material_count = manifest
        .definitions()
        .iter()
        .try_fold(0_usize, |count, definition| {
            count.checked_add(definition.materials().len())
        })
        .ok_or_else(|| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
    let expected_count = manifest
        .definitions()
        .len()
        .checked_add(material_count)
        .ok_or_else(|| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
    let mut expected = Vec::new();
    reserve_exact(&mut expected, expected_count, "raw manifest symbols")?;
    for definition in manifest.definitions() {
        if definition.code_size() == 0 {
            return Err(raw_symbol_error(
                usize::MAX,
                RawElfSymbolProblem::EmptyManifestRange,
            ));
        }
        let binding = match definition.linkage() {
            ArtifactDefinitionLinkage::CatalogEntry => object::elf::STB_GLOBAL,
            ArtifactDefinitionLinkage::InternalBody => object::elf::STB_LOCAL,
        };
        expected.push(ExpectedRawSymbol {
            name: ArtifactFunctionSymbol::new(manifest.artifact(), definition.identity())
                .linker_name(),
            binding,
            symbol_type: object::elf::STT_FUNC,
            size: definition.code_size(),
            map: ArtifactMapKind::Text,
            matched: false,
        });
        for (ordinal, material) in definition.materials().iter().enumerate() {
            if material.byte_len() == 0 {
                return Err(raw_symbol_error(
                    usize::MAX,
                    RawElfSymbolProblem::EmptyManifestRange,
                ));
            }
            let ordinal = u32::try_from(ordinal)
                .map_err(|_| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
            expected.push(ExpectedRawSymbol {
                name: material.linker_name(manifest.artifact(), definition.identity(), ordinal),
                binding: object::elf::STB_GLOBAL,
                symbol_type: object::elf::STT_OBJECT,
                size: material.byte_len(),
                map: ArtifactMapKind::Material,
                matched: false,
            });
        }
    }
    Ok(expected)
}

#[allow(clippy::too_many_lines)]
fn validate_raw_elf64(
    object_bytes: &[u8],
    manifest: &ArtifactManifest,
) -> Result<RawElfClosure, SafeArtifactLoadError> {
    let header = RawElfHeader::parse(object_bytes)
        .map_err(|_| raw_header_error(RawElfHeaderProblem::Identification))?;
    let endian = header
        .endian()
        .map_err(|_| raw_header_error(RawElfHeaderProblem::Identification))?;
    let ident = header.e_ident();
    if ident.magic != object::elf::ELFMAG
        || ident.class != object::elf::ELFCLASS64
        || ident.data != object::elf::ELFDATA2LSB
        || ident.version != object::elf::EV_CURRENT
        || ident.os_abi != object::elf::ELFOSABI_SYSV
        || ident.abi_version != 0
        || ident.padding != [0; 7]
    {
        return Err(raw_header_error(RawElfHeaderProblem::Identification));
    }
    if header.e_type(endian) != object::elf::ET_REL
        || header.e_machine(endian) != object::elf::EM_X86_64
        || header.e_version(endian) != u32::from(object::elf::EV_CURRENT)
        || Into::<u64>::into(header.e_entry(endian)) != 0
        || header.e_flags(endian) != 0
    {
        return Err(raw_header_error(RawElfHeaderProblem::Target));
    }
    if Into::<u64>::into(header.e_phoff(endian)) != 0
        || header.e_phentsize(endian) != 0
        || header.e_phnum(endian) != 0
    {
        return Err(raw_header_error(RawElfHeaderProblem::ProgramTable));
    }

    let section_count = usize::from(header.e_shnum(endian));
    let shstr_index = usize::from(header.e_shstrndx(endian));
    let section_table_offset = Into::<u64>::into(header.e_shoff(endian));
    let section_header_size = size_of::<object::elf::SectionHeader64<object::Endianness>>();
    if header.e_ehsize(endian) != size_of::<RawElfHeader>() as u16
        || header.e_shentsize(endian) != section_header_size as u16
        || section_count == 0
        || section_count >= usize::from(object::elf::SHN_LORESERVE)
        || shstr_index == 0
        || shstr_index >= section_count
        || header.e_shstrndx(endian) == object::elf::SHN_XINDEX
        || section_table_offset < size_of::<RawElfHeader>() as u64
        || !section_table_offset.is_multiple_of(ELF64_TABLE_ALIGNMENT)
    {
        return Err(raw_header_error(RawElfHeaderProblem::SectionTable));
    }
    let section_table_bytes = section_count
        .checked_mul(section_header_size)
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or_else(|| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
    let object_len = u64::try_from(object_bytes.len())
        .map_err(|_| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
    if section_table_offset
        .checked_add(section_table_bytes)
        .is_none_or(|end| end != object_len)
    {
        return Err(raw_header_error(RawElfHeaderProblem::FileEnvelope));
    }
    let sections = header
        .section_headers(endian, object_bytes)
        .map_err(|_| raw_header_error(RawElfHeaderProblem::SectionTable))?;
    if sections.len() != section_count || !raw_null_section_is_exact(&sections[0], endian) {
        return Err(raw_section_error(0, RawElfSectionProblem::NullHeader));
    }

    let shstr_header = &sections[shstr_index];
    if shstr_header.sh_type(endian) != object::elf::SHT_STRTAB {
        return Err(raw_section_error(
            shstr_index,
            RawElfSectionProblem::ShstrtabCardinality,
        ));
    }
    let shstr_data = shstr_header
        .data(endian, object_bytes)
        .map_err(|_| raw_section_error(shstr_index, RawElfSectionProblem::Contents))?;
    if shstr_data.first() != Some(&0) || shstr_data.last() != Some(&0) {
        return Err(raw_section_error(shstr_index, RawElfSectionProblem::Name));
    }
    let section_strings = shstr_header
        .strings(endian, object_bytes)
        .map_err(|_| raw_section_error(shstr_index, RawElfSectionProblem::Name))?
        .ok_or_else(|| raw_section_error(shstr_index, RawElfSectionProblem::Name))?;

    let mut section_names = Vec::new();
    let mut section_maps = Vec::new();
    let mut file_ranges = Vec::new();
    reserve_exact(&mut section_names, section_count, "raw section names")?;
    reserve_exact(&mut section_maps, section_count, "raw section classes")?;
    reserve_exact(&mut file_ranges, section_count, "raw section file ranges")?;
    section_names.push("");
    section_maps.push(None);

    let mut symtab_index = None;
    let mut strtab_index = None;
    let mut named_shstr_index = None;
    let mut note_index = None;
    let mut relocation_count = 0_usize;
    for (index, section) in sections.iter().enumerate().skip(1) {
        let name_bytes = section
            .name(endian, section_strings)
            .map_err(|_| raw_section_error(index, RawElfSectionProblem::Name))?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| raw_section_error(index, RawElfSectionProblem::Name))?;
        if name.is_empty() {
            return Err(raw_section_error(index, RawElfSectionProblem::Name));
        }
        section_names.push(name);
        section_maps.push(None);

        let section_type = section.sh_type(endian);
        let flags = Into::<u64>::into(section.sh_flags(endian));
        let address = Into::<u64>::into(section.sh_addr(endian));
        let offset = Into::<u64>::into(section.sh_offset(endian));
        let size = Into::<u64>::into(section.sh_size(endian));
        let alignment = Into::<u64>::into(section.sh_addralign(endian));
        let entry_size = Into::<u64>::into(section.sh_entsize(endian));
        let link = section.sh_link(endian);
        let info = section.sh_info(endian);
        if address != 0 || alignment == 0 || !alignment.is_power_of_two() {
            return Err(raw_section_error(
                index,
                RawElfSectionProblem::UnsupportedFields,
            ));
        }

        match section_type {
            object::elf::SHT_PROGBITS => {
                if flags & u64::from(object::elf::SHF_ALLOC) != 0 {
                    if size == 0 {
                        return Err(raw_section_error(
                            index,
                            RawElfSectionProblem::ZeroSizedAllocated,
                        ));
                    }
                    let (map, expected_flags) = if name.starts_with(".text") {
                        (
                            ArtifactMapKind::Text,
                            u64::from(object::elf::SHF_ALLOC | object::elf::SHF_EXECINSTR),
                        )
                    } else if name.starts_with(".rodata") {
                        (ArtifactMapKind::Material, u64::from(object::elf::SHF_ALLOC))
                    } else {
                        return Err(raw_section_error(
                            index,
                            RawElfSectionProblem::UnsupportedFields,
                        ));
                    };
                    if flags != expected_flags || link != 0 || info != 0 || entry_size != 0 {
                        return Err(raw_section_error(
                            index,
                            RawElfSectionProblem::UnsupportedFields,
                        ));
                    }
                    section_maps[index] = Some(map);
                } else {
                    if name != ".note.GNU-stack"
                        || flags != 0
                        || size != 0
                        || alignment != 1
                        || link != 0
                        || info != 0
                        || entry_size != 0
                        || note_index.replace(SectionIndex(index)).is_some()
                    {
                        return Err(raw_section_error(
                            index,
                            RawElfSectionProblem::NoteCardinality,
                        ));
                    }
                }
            }
            object::elf::SHT_RELA => {
                if flags != u64::from(object::elf::SHF_INFO_LINK)
                    || size == 0
                    || alignment != ELF64_TABLE_ALIGNMENT
                    || entry_size != size_of::<object::elf::Rela64<object::Endianness>>() as u64
                    || !size.is_multiple_of(entry_size)
                {
                    return Err(raw_section_error(
                        index,
                        RawElfSectionProblem::UnsupportedFields,
                    ));
                }
                relocation_count = relocation_count
                    .checked_add(usize::try_from(size / entry_size).map_err(|_| {
                        raw_relocation_error(index, usize::MAX, RawElfRelocationProblem::Table)
                    })?)
                    .ok_or_else(|| {
                        raw_relocation_error(index, usize::MAX, RawElfRelocationProblem::Table)
                    })?;
            }
            object::elf::SHT_SYMTAB => {
                if symtab_index.replace(SectionIndex(index)).is_some() {
                    return Err(raw_section_error(
                        index,
                        RawElfSectionProblem::SymtabCardinality,
                    ));
                }
            }
            object::elf::SHT_STRTAB => match name {
                ".strtab" => {
                    if strtab_index.replace(SectionIndex(index)).is_some() {
                        return Err(raw_section_error(
                            index,
                            RawElfSectionProblem::StrtabCardinality,
                        ));
                    }
                }
                ".shstrtab" => {
                    if named_shstr_index.replace(SectionIndex(index)).is_some() {
                        return Err(raw_section_error(
                            index,
                            RawElfSectionProblem::ShstrtabCardinality,
                        ));
                    }
                }
                _ => {
                    return Err(raw_section_error(
                        index,
                        RawElfSectionProblem::StrtabCardinality,
                    ));
                }
            },
            _ => {
                return Err(raw_section_error(
                    index,
                    RawElfSectionProblem::UnsupportedType,
                ));
            }
        }

        if size == 0 {
            if offset < size_of::<RawElfHeader>() as u64 || offset > section_table_offset {
                return Err(raw_section_error(index, RawElfSectionProblem::FileEnvelope));
            }
        } else {
            let end = offset
                .checked_add(size)
                .ok_or_else(|| raw_section_error(index, RawElfSectionProblem::FileEnvelope))?;
            if offset < size_of::<RawElfHeader>() as u64
                || end > section_table_offset
                || !offset.is_multiple_of(alignment)
                || section.data(endian, object_bytes).is_err()
            {
                return Err(raw_section_error(index, RawElfSectionProblem::FileEnvelope));
            }
            file_ranges.push(RawFileRange {
                section: SectionIndex(index),
                start: offset,
                end,
                alignment,
            });
        }
    }

    let symtab_index = symtab_index
        .ok_or_else(|| raw_section_error(usize::MAX, RawElfSectionProblem::SymtabCardinality))?;
    let strtab_index = strtab_index
        .ok_or_else(|| raw_section_error(usize::MAX, RawElfSectionProblem::StrtabCardinality))?;
    if named_shstr_index != Some(SectionIndex(shstr_index)) {
        return Err(raw_section_error(
            shstr_index,
            RawElfSectionProblem::ShstrtabCardinality,
        ));
    }
    let note_index = note_index
        .ok_or_else(|| raw_section_error(usize::MAX, RawElfSectionProblem::NoteCardinality))?;
    if !section_maps.contains(&Some(ArtifactMapKind::Text)) {
        return Err(raw_section_error(
            usize::MAX,
            RawElfSectionProblem::UnsupportedFields,
        ));
    }

    let symtab_header = &sections[symtab_index.0];
    let note_offset = Into::<u64>::into(sections[note_index.0].sh_offset(endian));
    let symtab_offset = Into::<u64>::into(symtab_header.sh_offset(endian));
    let preceding_end = file_ranges
        .iter()
        .filter(|range| range.end <= symtab_offset)
        .map(|range| range.end)
        .max()
        .unwrap_or(size_of::<RawElfHeader>() as u64);
    if note_offset != preceding_end
        || checked_align_up_u64(note_offset, ELF64_TABLE_ALIGNMENT) != Some(symtab_offset)
    {
        return Err(raw_section_error(
            note_index.0,
            RawElfSectionProblem::FileEnvelope,
        ));
    }
    let symbol_entry_size = size_of::<object::elf::Sym64<object::Endianness>>() as u64;
    let symbol_table_size = Into::<u64>::into(symtab_header.sh_size(endian));
    if section_names[symtab_index.0] != ".symtab"
        || Into::<u64>::into(symtab_header.sh_flags(endian)) != 0
        || symtab_header.sh_link(endian) != strtab_index.0 as u32
        || symtab_header.sh_info(endian) == 0
        || Into::<u64>::into(symtab_header.sh_addralign(endian)) != ELF64_TABLE_ALIGNMENT
        || Into::<u64>::into(symtab_header.sh_entsize(endian)) != symbol_entry_size
        || symbol_table_size == 0
        || !symbol_table_size.is_multiple_of(symbol_entry_size)
    {
        return Err(raw_section_error(
            symtab_index.0,
            RawElfSectionProblem::UnsupportedFields,
        ));
    }
    for table_index in [strtab_index, SectionIndex(shstr_index)] {
        let table = &sections[table_index.0];
        let bytes = table
            .data(endian, object_bytes)
            .map_err(|_| raw_section_error(table_index.0, RawElfSectionProblem::Contents))?;
        if Into::<u64>::into(table.sh_flags(endian)) != 0
            || table.sh_link(endian) != 0
            || table.sh_info(endian) != 0
            || Into::<u64>::into(table.sh_addralign(endian)) != 1
            || Into::<u64>::into(table.sh_entsize(endian)) != 0
            || bytes.first() != Some(&0)
            || bytes.last() != Some(&0)
        {
            return Err(raw_section_error(
                table_index.0,
                RawElfSectionProblem::UnsupportedFields,
            ));
        }
    }

    file_ranges.sort_unstable_by_key(|range| (range.start, range.end, range.section.0));
    let mut cursor = size_of::<RawElfHeader>() as u64;
    for range in &file_ranges {
        let expected = checked_align_up_u64(cursor, range.alignment)
            .ok_or_else(|| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
        let padding_start = usize::try_from(cursor)
            .map_err(|_| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
        let padding_end = usize::try_from(range.start)
            .map_err(|_| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
        if range.start != expected
            || object_bytes
                .get(padding_start..padding_end)
                .is_none_or(|padding| padding.iter().any(|byte| *byte != 0))
        {
            return Err(raw_section_error(
                range.section.0,
                RawElfSectionProblem::FileEnvelope,
            ));
        }
        cursor = range.end;
    }
    let expected_section_table = checked_align_up_u64(cursor, ELF64_TABLE_ALIGNMENT)
        .ok_or_else(|| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
    let padding_start =
        usize::try_from(cursor).map_err(|_| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
    let padding_end = usize::try_from(section_table_offset)
        .map_err(|_| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
    if section_table_offset != expected_section_table
        || object_bytes
            .get(padding_start..padding_end)
            .is_none_or(|padding| padding.iter().any(|byte| *byte != 0))
    {
        return Err(raw_header_error(RawElfHeaderProblem::FileEnvelope));
    }

    let section_table = header
        .sections(endian, object_bytes)
        .map_err(|_| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
    let symbol_table = symtab_header
        .symbols(endian, object_bytes, &section_table, symtab_index)
        .map_err(|_| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?
        .ok_or_else(|| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
    let symbol_count = usize::try_from(symbol_table_size / symbol_entry_size)
        .map_err(|_| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
    let first_nonlocal = usize::try_from(symtab_header.sh_info(endian))
        .map_err(|_| raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table))?;
    if symbol_table.len() != symbol_count || first_nonlocal > symbol_count {
        return Err(raw_symbol_error(usize::MAX, RawElfSymbolProblem::Table));
    }

    let mut expected = expected_raw_symbols(manifest)?;
    let mut owned_ranges = Vec::new();
    let mut manifest_symbols = Vec::new();
    let mut text_symbols = Vec::new();
    reserve_exact(&mut owned_ranges, expected.len(), "raw owned symbol ranges")?;
    reserve_exact(
        &mut manifest_symbols,
        symbol_count,
        "raw manifest symbol map",
    )?;
    reserve_exact(&mut text_symbols, symbol_count, "raw text symbol map")?;
    manifest_symbols.resize(symbol_count, false);
    text_symbols.resize(symbol_count, false);
    let mut file_symbol_count = 0_usize;
    let expected_file_symbol = format!("dreamvm-{}.o", manifest.artifact());
    for (symbol_index, symbol) in symbol_table.enumerate() {
        let name_bytes = symbol
            .name(endian, symbol_table.strings())
            .map_err(|_| raw_symbol_error(symbol_index.0, RawElfSymbolProblem::Name))?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| raw_symbol_error(symbol_index.0, RawElfSymbolProblem::Name))?;
        let value = Into::<u64>::into(symbol.st_value(endian));
        let size = Into::<u64>::into(symbol.st_size(endian));
        let section_index = symbol.st_shndx(endian);
        if symbol_index == SymbolIndex(0) {
            if !name.is_empty()
                || symbol.st_info() != 0
                || symbol.st_other() != 0
                || section_index != object::elf::SHN_UNDEF
                || value != 0
                || size != 0
            {
                return Err(raw_symbol_error(0, RawElfSymbolProblem::Null));
            }
            continue;
        }
        if symbol.is_undefined(endian) {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::Undefined,
            ));
        }
        if symbol.is_common(endian) {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::Common,
            ));
        }
        if symbol.st_type() == object::elf::STT_GNU_IFUNC {
            return Err(raw_symbol_error(symbol_index.0, RawElfSymbolProblem::Ifunc));
        }
        if symbol.st_other() != object::elf::STV_DEFAULT {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::Visibility,
            ));
        }
        if (symbol_index.0 < first_nonlocal) != (symbol.st_bind() == object::elf::STB_LOCAL) {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::Binding,
            ));
        }
        if symbol.st_type() == object::elf::STT_FILE {
            if symbol.st_bind() != object::elf::STB_LOCAL
                || section_index != object::elf::SHN_ABS
                || value != 0
                || size != 0
                || name != expected_file_symbol
            {
                return Err(raw_symbol_error(
                    symbol_index.0,
                    RawElfSymbolProblem::ManifestShape,
                ));
            }
            file_symbol_count = file_symbol_count
                .checked_add(1)
                .ok_or_else(|| raw_symbol_error(symbol_index.0, RawElfSymbolProblem::Table))?;
            continue;
        }
        if section_index >= object::elf::SHN_LORESERVE {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::ReservedSection,
            ));
        }
        if !matches!(
            symbol.st_bind(),
            object::elf::STB_LOCAL | object::elf::STB_GLOBAL
        ) {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::Binding,
            ));
        }
        if !matches!(
            symbol.st_type(),
            object::elf::STT_FUNC | object::elf::STT_OBJECT
        ) {
            return Err(raw_symbol_error(symbol_index.0, RawElfSymbolProblem::Type));
        }
        if name.is_empty() {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::UnnamedAlias,
            ));
        }
        let Some(expected_index) = expected.iter().position(|expected| expected.name == name)
        else {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::UnexpectedAlias,
            ));
        };
        let expected_symbol = &mut expected[expected_index];
        let section_index = usize::from(section_index);
        if expected_symbol.matched
            || expected_symbol.binding != symbol.st_bind()
            || expected_symbol.symbol_type != symbol.st_type()
            || expected_symbol.size != size
            || size == 0
            || section_index == 0
            || section_index >= sections.len()
            || section_maps[section_index] != Some(expected_symbol.map)
        {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::ManifestShape,
            ));
        }
        let section_size = Into::<u64>::into(sections[section_index].sh_size(endian));
        let end = value
            .checked_add(size)
            .ok_or_else(|| raw_symbol_error(symbol_index.0, RawElfSymbolProblem::OwnedRange))?;
        if end > section_size {
            return Err(raw_symbol_error(
                symbol_index.0,
                RawElfSymbolProblem::OwnedRange,
            ));
        }
        expected_symbol.matched = true;
        manifest_symbols[symbol_index.0] = true;
        text_symbols[symbol_index.0] = expected_symbol.map == ArtifactMapKind::Text;
        owned_ranges.push(RawOwnedRange {
            section: SectionIndex(section_index),
            start: value,
            end,
        });
    }
    if file_symbol_count != 1 {
        return Err(raw_symbol_error(
            usize::MAX,
            RawElfSymbolProblem::ManifestShape,
        ));
    }
    if let Some(expected_index) = expected.iter().position(|expected| !expected.matched) {
        return Err(raw_symbol_error(
            expected_index,
            RawElfSymbolProblem::MissingManifestSymbol,
        ));
    }

    owned_ranges.sort_unstable_by_key(|range| (range.section.0, range.start, range.end));
    let mut range_index = 0_usize;
    for (section_index, map) in section_maps.iter().enumerate().skip(1) {
        if map.is_none() {
            continue;
        }
        let section_size = Into::<u64>::into(sections[section_index].sh_size(endian));
        let mut cursor = 0_u64;
        let first = range_index;
        while range_index < owned_ranges.len()
            && owned_ranges[range_index].section == SectionIndex(section_index)
        {
            let range = owned_ranges[range_index];
            if range.start != cursor || range.end <= range.start {
                return Err(raw_symbol_error(
                    range_index,
                    RawElfSymbolProblem::OwnedRange,
                ));
            }
            cursor = range.end;
            range_index += 1;
        }
        if range_index == first || cursor != section_size {
            return Err(raw_symbol_error(
                range_index,
                RawElfSymbolProblem::OwnedRange,
            ));
        }
    }
    if range_index != owned_ranges.len() {
        return Err(raw_symbol_error(
            range_index,
            RawElfSymbolProblem::OwnedRange,
        ));
    }

    let mut relocations = Vec::new();
    let mut relocation_source_seen = Vec::new();
    reserve_exact(&mut relocations, relocation_count, "raw RELA inventory")?;
    reserve_exact(
        &mut relocation_source_seen,
        sections.len(),
        "raw RELA source inventory",
    )?;
    relocation_source_seen.resize(sections.len(), false);
    for (section_index, section) in sections.iter().enumerate().skip(1) {
        if section.sh_type(endian) != object::elf::SHT_RELA {
            continue;
        }
        if section.sh_link(endian) != symtab_index.0 as u32 {
            return Err(raw_relocation_error(
                section_index,
                usize::MAX,
                RawElfRelocationProblem::Link,
            ));
        }
        let source = usize::try_from(section.sh_info(endian)).map_err(|_| {
            raw_relocation_error(section_index, usize::MAX, RawElfRelocationProblem::Source)
        })?;
        if source == 0
            || source >= sections.len()
            || section_maps[source] != Some(ArtifactMapKind::Text)
        {
            return Err(raw_relocation_error(
                section_index,
                usize::MAX,
                RawElfRelocationProblem::Source,
            ));
        }
        if relocation_source_seen[source] {
            return Err(raw_relocation_error(
                section_index,
                usize::MAX,
                RawElfRelocationProblem::DuplicateSource,
            ));
        }
        relocation_source_seen[source] = true;
        if section_names[section_index]
            .strip_prefix(".rela")
            .is_none_or(|name| name != section_names[source])
        {
            return Err(raw_relocation_error(
                section_index,
                usize::MAX,
                RawElfRelocationProblem::Name,
            ));
        }
        let (entries, linked) = section
            .rela(endian, object_bytes)
            .map_err(|_| {
                raw_relocation_error(section_index, usize::MAX, RawElfRelocationProblem::Table)
            })?
            .ok_or_else(|| {
                raw_relocation_error(section_index, usize::MAX, RawElfRelocationProblem::Table)
            })?;
        if linked != symtab_index {
            return Err(raw_relocation_error(
                section_index,
                usize::MAX,
                RawElfRelocationProblem::Link,
            ));
        }
        let source_size = Into::<u64>::into(sections[source].sh_size(endian));
        for (ordinal, relocation) in entries.iter().enumerate() {
            let relocation_type = relocation.r_type(endian, false);
            let addend = Into::<i64>::into(relocation.r_addend(endian));
            if relocation_type != object::elf::R_X86_64_PLT32 {
                return Err(raw_relocation_error(
                    section_index,
                    ordinal,
                    RawElfRelocationProblem::Type,
                ));
            }
            if addend != -4 {
                return Err(raw_relocation_error(
                    section_index,
                    ordinal,
                    RawElfRelocationProblem::Addend,
                ));
            }
            let symbol = usize::try_from(relocation.r_sym(endian, false)).map_err(|_| {
                raw_relocation_error(section_index, ordinal, RawElfRelocationProblem::Symbol)
            })?;
            if symbol == 0
                || symbol >= symbol_count
                || !manifest_symbols[symbol]
                || !text_symbols[symbol]
            {
                return Err(raw_relocation_error(
                    section_index,
                    ordinal,
                    RawElfRelocationProblem::Symbol,
                ));
            }
            let offset = Into::<u64>::into(relocation.r_offset(endian));
            let relocation_end = offset.checked_add(RELOCATION_FIELD_BYTES as u64);
            if relocation_end.is_none_or(|end| end > source_size)
                || !owned_ranges.iter().any(|range| {
                    range.section == SectionIndex(source)
                        && offset >= range.start
                        && relocation_end.is_some_and(|end| end <= range.end)
                })
            {
                return Err(raw_relocation_error(
                    section_index,
                    ordinal,
                    RawElfRelocationProblem::Bounds,
                ));
            }
            relocations.push(RawRelocation {
                section: SectionIndex(section_index),
                source: SectionIndex(source),
                offset,
                symbol: SymbolIndex(symbol),
                relocation_type,
                addend,
                consumed: false,
            });
        }
    }
    if relocations.len() != relocation_count || relocations.len() != manifest.relocations().len() {
        return Err(raw_relocation_error(
            usize::MAX,
            usize::MAX,
            RawElfRelocationProblem::Inventory,
        ));
    }

    let expected_string_bytes = expected.iter().try_fold(0_usize, |bytes, expected| {
        bytes.checked_add(expected.name.capacity())
    });
    let mut validation_peak_bytes = size_of::<RawElfClosure>();
    for bytes in [
        section_names.capacity().checked_mul(size_of::<&str>()),
        section_maps
            .capacity()
            .checked_mul(size_of::<Option<ArtifactMapKind>>()),
        file_ranges
            .capacity()
            .checked_mul(size_of::<RawFileRange>()),
        expected
            .capacity()
            .checked_mul(size_of::<ExpectedRawSymbol>()),
        expected_string_bytes,
        owned_ranges
            .capacity()
            .checked_mul(size_of::<RawOwnedRange>()),
        manifest_symbols.capacity().checked_mul(size_of::<bool>()),
        text_symbols.capacity().checked_mul(size_of::<bool>()),
        relocation_source_seen
            .capacity()
            .checked_mul(size_of::<bool>()),
        relocations
            .capacity()
            .checked_mul(size_of::<RawRelocation>()),
    ] {
        validation_peak_bytes = validation_peak_bytes
            .checked_add(bytes.ok_or_else(|| raw_header_error(RawElfHeaderProblem::FileEnvelope))?)
            .ok_or_else(|| raw_header_error(RawElfHeaderProblem::FileEnvelope))?;
    }
    Ok(RawElfClosure {
        relocations,
        validation_peak_bytes,
    })
}

#[allow(clippy::too_many_lines)]
fn build_plan(
    object_bytes: &[u8],
    manifest: &ArtifactManifest,
    target_page_size: impl FnOnce() -> usize,
) -> Result<(BuildPlan, usize), SafeArtifactLoadError> {
    let mut raw_elf = validate_raw_elf64(object_bytes, manifest)?;
    let file = object::File::parse(object_bytes)?;
    if file.format() != object::BinaryFormat::Elf
        || file.architecture() != object::Architecture::X86_64
        || !file.is_little_endian()
        || !file.is_64()
        || file.kind() != object::ObjectKind::Relocatable
    {
        return Err(SafeArtifactLoadError::IncompatibleObject {
            actual: format!(
                "{:?}/{:?}/{:?}/{}-bit/{:?}",
                file.format(),
                file.architecture(),
                file.endianness(),
                if file.is_64() { 64 } else { 32 },
                file.kind()
            ),
        });
    }

    let allocated_count = file
        .sections()
        .filter_map(|section| is_elf_allocated(section.flags()).ok())
        .filter(|allocated| *allocated)
        .count();
    let relocation_count = raw_elf.relocations.len();
    let material_count = manifest
        .definitions()
        .iter()
        .try_fold(0_usize, |count, definition| {
            count.checked_add(definition.materials().len())
        });
    let material_count = material_count.ok_or(SafeArtifactLoadError::LayoutOverflow {
        map: ArtifactMapKind::Material,
        section: usize::MAX,
    })?;

    let mut plan = BuildPlan {
        sections: Vec::new(),
        definitions: Vec::new(),
        materials: Vec::new(),
        coverage: Vec::new(),
        patches: Vec::new(),
        text: MapLayout::absent(),
        material: MapLayout::absent(),
        scratch_peak_bytes: 0,
    };
    reserve_exact(&mut plan.sections, allocated_count, "allocated sections")?;
    reserve_exact(
        &mut plan.definitions,
        manifest.definitions().len(),
        "definitions",
    )?;
    reserve_exact(&mut plan.materials, material_count, "materials")?;
    reserve_exact(
        &mut plan.coverage,
        manifest
            .definitions()
            .len()
            .checked_add(material_count)
            .ok_or(SafeArtifactLoadError::LayoutOverflow {
                map: ArtifactMapKind::Material,
                section: usize::MAX,
            })?,
        "allocated-byte coverage",
    )?;
    reserve_exact(&mut plan.patches, relocation_count, "relocations")?;

    for section in file.sections() {
        let flags = match section.flags() {
            SectionFlags::Elf { sh_flags } => sh_flags,
            _ => {
                return Err(SafeArtifactLoadError::MissingElfSectionFlags {
                    section: section.index().0,
                });
            }
        };
        if flags & u64::from(object::elf::SHF_ALLOC) == 0 {
            continue;
        }
        let name = section.name()?;
        if name.is_empty() {
            return Err(SafeArtifactLoadError::EmptyAllocatedSectionName {
                section: section.index().0,
            });
        }
        let map = classify_allocated_section(section.index().0, name, section.kind(), flags)?;
        if section.address() != 0 {
            return Err(SafeArtifactLoadError::NonzeroSectionAddress {
                section: section.index().0,
                name: name.to_owned(),
                address: section.address(),
            });
        }
        let size = usize::try_from(section.size()).map_err(|_| {
            SafeArtifactLoadError::SectionExtentConversion {
                section: section.index().0,
                name: name.to_owned(),
            }
        })?;
        if size == 0 {
            return Err(SafeArtifactLoadError::ZeroSizedAllocatedSection {
                section: section.index().0,
            });
        }
        let alignment = usize::try_from(section.align()).map_err(|_| {
            SafeArtifactLoadError::SectionExtentConversion {
                section: section.index().0,
                name: name.to_owned(),
            }
        })?;
        let data = section.data()?;
        let Some((file_offset, file_size)) = section.file_range() else {
            return Err(SafeArtifactLoadError::SectionContentsExtent {
                section: section.index().0,
                name: name.to_owned(),
            });
        };
        let object_offset = usize::try_from(file_offset).map_err(|_| {
            SafeArtifactLoadError::SectionExtentConversion {
                section: section.index().0,
                name: name.to_owned(),
            }
        })?;
        let file_size = usize::try_from(file_size).map_err(|_| {
            SafeArtifactLoadError::SectionExtentConversion {
                section: section.index().0,
                name: name.to_owned(),
            }
        })?;
        if data.len() != size
            || file_size != size
            || object_offset
                .checked_add(size)
                .is_none_or(|end| end > object_bytes.len())
        {
            return Err(SafeArtifactLoadError::SectionContentsExtent {
                section: section.index().0,
                name: name.to_owned(),
            });
        }
        plan.sections.push(SectionPlan {
            index: section.index(),
            map,
            object_offset,
            size,
            alignment,
            map_offset: 0,
            verified_alignment: None,
        });
    }

    // Target-page acquisition and policy follow the closed allocated-section
    // inventory. This ordering keeps malformed or excluded sections from being
    // hidden by a platform failure in tests or a future adapter.
    let page_size = target_page_size();
    validate_target_page_size(page_size)?;
    for section in &mut plan.sections {
        let object_section = file.section_by_index(section.index)?;
        section.alignment = validate_section_alignment(
            section.index.0,
            object_section.name()?,
            object_section.align(),
            page_size,
        )?;
    }
    plan.text = layout_sections(&mut plan.sections, ArtifactMapKind::Text, page_size)?;
    plan.material = layout_sections(&mut plan.sections, ArtifactMapKind::Material, page_size)?;
    if plan.text.logical_bytes == 0 {
        return Err(SafeArtifactLoadError::MissingText);
    }

    let mut transient_symbol_bytes = 0;
    for definition in manifest.definitions() {
        let name =
            ArtifactFunctionSymbol::new(manifest.artifact(), definition.identity()).linker_name();
        transient_symbol_bytes = transient_symbol_bytes.max(name.capacity());
        let symbol =
            file.symbol_by_name(&name)
                .ok_or(SafeArtifactLoadError::MissingDefinition {
                    definition: definition.identity(),
                })?;
        drop(name);
        let Some(section_index) = symbol.section_index() else {
            return Err(SafeArtifactLoadError::IncompatibleDefinition {
                definition: definition.identity(),
            });
        };
        let section = section_by_index(&plan.sections, section_index).ok_or(
            SafeArtifactLoadError::IncompatibleDefinition {
                definition: definition.identity(),
            },
        )?;
        let object_section = file.section_by_index(section_index)?;
        let Some((section_offset, size)) = checked_symbol_offset(
            section,
            object_section.address(),
            symbol.address(),
            symbol.size(),
        ) else {
            return Err(SafeArtifactLoadError::IncompatibleDefinition {
                definition: definition.identity(),
            });
        };
        if section.map != ArtifactMapKind::Text
            || !symbol.is_definition()
            || symbol.kind() != SymbolKind::Text
            || symbol.is_weak()
            || size == 0
            || symbol.size() != definition.code_size()
            || !expected_definition_linkage(
                definition.linkage(),
                symbol.scope(),
                symbol.is_global(),
                symbol.is_local(),
            )
        {
            return Err(SafeArtifactLoadError::IncompatibleDefinition {
                definition: definition.identity(),
            });
        }
        let map_offset = section.map_offset.checked_add(section_offset).ok_or(
            SafeArtifactLoadError::LayoutOverflow {
                map: ArtifactMapKind::Text,
                section: section.index.0,
            },
        )?;
        plan.definitions.push(DefinitionPlan {
            identity: definition.identity(),
            symbol: symbol.index(),
            section: section_index,
            section_offset,
            size,
            map_offset,
        });
        plan.coverage.push(CoverageRange {
            section: section_index,
            start: section_offset,
            end: section_offset.checked_add(size).ok_or(
                SafeArtifactLoadError::IncompatibleDefinition {
                    definition: definition.identity(),
                },
            )?,
        });

        for (ordinal, material) in definition.materials().iter().enumerate() {
            let ordinal = u32::try_from(ordinal).map_err(|_| {
                SafeArtifactLoadError::IncompatibleMaterial {
                    definition: definition.identity(),
                    ordinal: u32::MAX,
                }
            })?;
            let material_name =
                material.linker_name(manifest.artifact(), definition.identity(), ordinal);
            transient_symbol_bytes = transient_symbol_bytes.max(material_name.capacity());
            let symbol = file.symbol_by_name(&material_name).ok_or(
                SafeArtifactLoadError::MissingMaterial {
                    definition: definition.identity(),
                    ordinal,
                },
            )?;
            drop(material_name);
            let Some(section_index) = symbol.section_index() else {
                return Err(SafeArtifactLoadError::IncompatibleMaterial {
                    definition: definition.identity(),
                    ordinal,
                });
            };
            let section = section_by_index(&plan.sections, section_index).ok_or(
                SafeArtifactLoadError::IncompatibleMaterial {
                    definition: definition.identity(),
                    ordinal,
                },
            )?;
            let object_section = file.section_by_index(section_index)?;
            let Some((section_offset, size)) = checked_symbol_offset(
                section,
                object_section.address(),
                symbol.address(),
                symbol.size(),
            ) else {
                return Err(SafeArtifactLoadError::IncompatibleMaterial {
                    definition: definition.identity(),
                    ordinal,
                });
            };
            if section.map != ArtifactMapKind::Material
                || !symbol.is_definition()
                || symbol.kind() != SymbolKind::Data
                || symbol.is_weak()
                || !symbol.is_global()
                || symbol.scope() != SymbolScope::Dynamic
                || symbol.size() != material.byte_len()
            {
                return Err(SafeArtifactLoadError::IncompatibleMaterial {
                    definition: definition.identity(),
                    ordinal,
                });
            }
            let object_start = section.object_offset.checked_add(section_offset).ok_or(
                SafeArtifactLoadError::CopyBounds {
                    section: section.index.0,
                },
            )?;
            let object_end =
                object_start
                    .checked_add(size)
                    .ok_or(SafeArtifactLoadError::CopyBounds {
                        section: section.index.0,
                    })?;
            let bytes = object_bytes.get(object_start..object_end).ok_or(
                SafeArtifactLoadError::CopyBounds {
                    section: section.index.0,
                },
            )?;
            material.validate_bytes(bytes)?;
            let map_offset = section.map_offset.checked_add(section_offset).ok_or(
                SafeArtifactLoadError::LayoutOverflow {
                    map: ArtifactMapKind::Material,
                    section: section.index.0,
                },
            )?;
            plan.materials.push(MaterialPlan {
                definition: definition.identity(),
                ordinal,
                kind: material.kind(),
                symbol: symbol.index(),
                section: section_index,
                section_offset,
                size,
                map_offset,
                sha256: *material.sha256().as_bytes(),
            });
            plan.coverage.push(CoverageRange {
                section: section_index,
                start: section_offset,
                end: section_offset.checked_add(size).ok_or(
                    SafeArtifactLoadError::IncompatibleMaterial {
                        definition: definition.identity(),
                        ordinal,
                    },
                )?,
            });
        }
    }

    for symbol in file.symbols() {
        let name = symbol.name()?;
        if symbol.is_undefined() && !name.is_empty() {
            return Err(SafeArtifactLoadError::UndefinedSymbol {
                symbol: name.to_owned(),
            });
        }
        let Some(section_index) = symbol.section_index() else {
            continue;
        };
        if section_by_index(&plan.sections, section_index).is_none() || name.is_empty() {
            continue;
        }
        let expected = plan
            .definitions
            .iter()
            .any(|definition| definition.symbol == symbol.index())
            || plan
                .materials
                .iter()
                .any(|material| material.symbol == symbol.index());
        if !expected {
            return Err(SafeArtifactLoadError::UnexpectedAllocatedSymbol {
                section: section_index.0,
                symbol: name.to_owned(),
            });
        }
    }
    validate_coverage(&plan.sections, &mut plan.coverage)?;

    for section in file.sections() {
        for (relocation_offset, relocation) in section.relocations() {
            let source_section = section_by_index(&plan.sections, section.index()).ok_or(
                SafeArtifactLoadError::UnsupportedRelocationSource {
                    section: section.index().0,
                },
            )?;
            if source_section.map != ArtifactMapKind::Text {
                return Err(SafeArtifactLoadError::UnsupportedRelocationSource {
                    section: section.index().0,
                });
            }
            validate_relocation_shape(
                relocation.kind(),
                relocation.encoding(),
                relocation.size(),
                relocation.addend(),
                relocation.has_implicit_addend(),
            )?;
            if relocation.subtractor().is_some() {
                return Err(SafeArtifactLoadError::UnsupportedRelocationTarget {
                    class: RelocationTargetClass::Unknown,
                });
            }

            let raw_symbol = match relocation.target() {
                RelocationTarget::Symbol(symbol) => symbol,
                _ => {
                    return Err(SafeArtifactLoadError::RawElfRelocation {
                        section: section.index().0,
                        relocation: usize::MAX,
                        problem: RawElfRelocationProblem::Inventory,
                    });
                }
            };
            raw_elf.consume_relocation(
                section.index(),
                relocation_offset,
                raw_symbol,
                object::elf::R_X86_64_PLT32,
                relocation.addend(),
            )?;

            let section_relative = relocation_offset
                .checked_sub(section.address())
                .and_then(|offset| usize::try_from(offset).ok())
                .ok_or(SafeArtifactLoadError::UnknownRelocationSource {
                    section: section.index().0,
                    offset: relocation_offset,
                })?;
            let source = plan
                .definitions
                .iter()
                .find(|definition| {
                    definition.section == section.index()
                        && section_relative >= definition.section_offset
                        && definition
                            .section_offset
                            .checked_add(definition.size)
                            .is_some_and(|end| section_relative < end)
                })
                .ok_or(SafeArtifactLoadError::UnknownRelocationSource {
                    section: section.index().0,
                    offset: relocation_offset,
                })?;
            let definition_offset = section_relative.checked_sub(source.section_offset).ok_or(
                SafeArtifactLoadError::UnknownRelocationSource {
                    section: section.index().0,
                    offset: relocation_offset,
                },
            )?;

            let target = match relocation.target() {
                RelocationTarget::Symbol(symbol_index) => {
                    if let Some(target) = plan
                        .definitions
                        .iter()
                        .find(|definition| definition.symbol == symbol_index)
                    {
                        validate_relocation_target(RelocationTargetClass::LocalText)?;
                        target
                    } else if plan
                        .materials
                        .iter()
                        .any(|material| material.symbol == symbol_index)
                    {
                        validate_relocation_target(RelocationTargetClass::LocalMaterial)?;
                        unreachable!("material relocation target must reject")
                    } else {
                        let symbol = file.symbol_by_index(symbol_index)?;
                        let class = if symbol.is_undefined() {
                            if symbol.name()?.is_empty() {
                                RelocationTargetClass::Undefined
                            } else {
                                RelocationTargetClass::External
                            }
                        } else {
                            RelocationTargetClass::Unknown
                        };
                        validate_relocation_target(class)?;
                        unreachable!("non-text relocation target must reject")
                    }
                }
                RelocationTarget::Section(_) => {
                    validate_relocation_target(RelocationTargetClass::Section)?;
                    unreachable!("section relocation target must reject")
                }
                RelocationTarget::Absolute => {
                    validate_relocation_target(RelocationTargetClass::Absolute)?;
                    unreachable!("absolute relocation target must reject")
                }
                _ => {
                    validate_relocation_target(RelocationTargetClass::Unknown)?;
                    unreachable!("unknown relocation target must reject")
                }
            };
            let (map_offset, bytes) = plan_relocation_bounds(RelocationBoundsInput {
                definition: source.identity,
                definition_offset,
                code_size: source.size,
                section: source.section.0,
                section_offset: section_relative,
                section_size: source_section.size,
                map_offset: source_section.map_offset,
                text_size: plan.text.logical_bytes,
                target_map_offset: target.map_offset,
                addend: relocation.addend(),
            })?;
            plan.patches.push(RelocationPatch {
                record: ArtifactRelocation::new(
                    source.identity,
                    u64::try_from(definition_offset)
                        .map_err(|_| SafeArtifactLoadError::RelocationRange)?,
                    target.identity,
                    ArtifactRelocationKind::PltRelative,
                    ManifestRelocationEncoding::X86Branch,
                    32,
                    -4,
                ),
                map_offset,
                bytes,
            });
        }
    }
    plan.patches.sort_unstable_by_key(|patch| patch.record);
    if plan
        .patches
        .iter()
        .map(|patch| patch.record)
        .ne(manifest.relocations().iter().copied())
    {
        return Err(SafeArtifactLoadError::RelocationInventoryMismatch);
    }
    let raw_retained_bytes =
        raw_elf
            .retained_bytes()
            .ok_or(SafeArtifactLoadError::LayoutOverflow {
                map: ArtifactMapKind::Text,
                section: usize::MAX,
            })?;
    let concurrent_scratch = scratch_bytes(&plan, transient_symbol_bytes)
        .and_then(|bytes| bytes.checked_add(raw_retained_bytes))
        .ok_or(SafeArtifactLoadError::LayoutOverflow {
            map: ArtifactMapKind::Text,
            section: usize::MAX,
        })?;
    plan.scratch_peak_bytes = raw_elf.validation_peak_bytes.max(concurrent_scratch);
    raw_elf.finish()?;
    Ok((plan, page_size))
}

fn validate_actual_alignments(
    plan: &mut BuildPlan,
    text_base: usize,
    material_base: Option<usize>,
    page_size: usize,
) -> Result<(), SafeArtifactLoadError> {
    if !text_base.is_multiple_of(page_size) {
        return Err(SafeArtifactLoadError::ActualMapAlignment {
            map: ArtifactMapKind::Text,
            page_size,
        });
    }
    if let Some(base) = material_base
        && !base.is_multiple_of(page_size)
    {
        return Err(SafeArtifactLoadError::ActualMapAlignment {
            map: ArtifactMapKind::Material,
            page_size,
        });
    }
    for section in &mut plan.sections {
        let base = match section.map {
            ArtifactMapKind::Text => text_base,
            ArtifactMapKind::Material => {
                material_base.ok_or(SafeArtifactLoadError::ActualMapAlignment {
                    map: ArtifactMapKind::Material,
                    page_size,
                })?
            }
        };
        let actual = base.checked_add(section.map_offset).ok_or(
            SafeArtifactLoadError::ActualAddressOverflow {
                section: section.index.0,
            },
        )?;
        if !actual.is_multiple_of(section.alignment) {
            return Err(SafeArtifactLoadError::ActualSectionAlignment {
                section: section.index.0,
                alignment: section.alignment,
            });
        }
        section.verified_alignment = Some(section.alignment);
    }
    Ok(())
}

fn create_map(
    accounting: &ArtifactAccountingScope,
    kind: ArtifactMapKind,
    layout: MapLayout,
) -> Result<TrackedMap<MmapMut>, SafeArtifactLoadError> {
    let map = MmapMut::map_anon(layout.logical_bytes)
        .map_err(|source| SafeArtifactLoadError::MapAllocation { map: kind, source })?;
    Ok(TrackedMap::new(
        accounting.clone(),
        map,
        kind,
        layout.mapped_bytes,
    ))
}

fn copy_sections(
    object_bytes: &[u8],
    plan: &BuildPlan,
    text: &mut TrackedMap<MmapMut>,
    material: Option<&mut TrackedMap<MmapMut>>,
    hooks: &impl LoaderHooks,
) -> Result<(), SafeArtifactLoadError> {
    let mut material = material;
    for (ordinal, section) in plan.sections.iter().enumerate() {
        let object_end = section.object_offset.checked_add(section.size).ok_or(
            SafeArtifactLoadError::CopyBounds {
                section: section.index.0,
            },
        )?;
        let map_end = section.map_offset.checked_add(section.size).ok_or(
            SafeArtifactLoadError::CopyBounds {
                section: section.index.0,
            },
        )?;
        let source = object_bytes.get(section.object_offset..object_end).ok_or(
            SafeArtifactLoadError::CopyBounds {
                section: section.index.0,
            },
        )?;
        let destination = match section.map {
            ArtifactMapKind::Text => text.bytes_mut().get_mut(section.map_offset..map_end),
            ArtifactMapKind::Material => material
                .as_deref_mut()
                .and_then(|map| map.bytes_mut().get_mut(section.map_offset..map_end)),
        }
        .ok_or(SafeArtifactLoadError::CopyBounds {
            section: section.index.0,
        })?;
        destination.copy_from_slice(source);
        hooks.checkpoint(
            LoadStage::SectionCopied(ordinal),
            writable_observation(Some(text), material.as_deref()),
        )?;
    }
    Ok(())
}

fn apply_relocations(
    plan: &BuildPlan,
    text: &mut TrackedMap<MmapMut>,
    material: Option<&TrackedMap<MmapMut>>,
    hooks: &impl LoaderHooks,
) -> Result<(), SafeArtifactLoadError> {
    for (ordinal, patch) in plan.patches.iter().enumerate() {
        let end = patch.map_offset.checked_add(RELOCATION_FIELD_BYTES).ok_or(
            SafeArtifactLoadError::RelocationWriteBounds {
                relocation: ordinal,
            },
        )?;
        let field = text.bytes_mut().get_mut(patch.map_offset..end).ok_or(
            SafeArtifactLoadError::RelocationWriteBounds {
                relocation: ordinal,
            },
        )?;
        field.copy_from_slice(&patch.bytes);
        hooks.relocation_applied();
        hooks.checkpoint(
            LoadStage::RelocationApplied(ordinal),
            writable_observation(Some(text), material),
        )?;
    }
    Ok(())
}

fn draft_facts(
    object_bytes: usize,
    page_size: usize,
    plan: &BuildPlan,
) -> Result<ArtifactLoadFacts, SafeArtifactLoadError> {
    let mut sections = Vec::new();
    reserve_exact(&mut sections, plan.sections.len(), "retained section facts")?;
    for section in &plan.sections {
        sections.push(SectionAlignmentFact {
            section: section.index.0,
            map: section.map,
            map_offset: section.map_offset,
            content_bytes: section.size,
            requested: section.alignment,
            verified: section
                .verified_alignment
                .expect("actual alignment closes before retained facts"),
        });
    }

    let mut definitions = Vec::new();
    reserve_exact(
        &mut definitions,
        plan.definitions.len(),
        "retained definition facts",
    )?;
    definitions.extend(
        plan.definitions
            .iter()
            .map(|definition| DefinitionPlacementFact {
                identity: definition.identity,
                source_section: definition.section.0,
                section_relative_offset: definition.section_offset,
                text_offset: definition.map_offset,
                code_size: definition.size,
            }),
    );

    let mut materials = Vec::new();
    reserve_exact(
        &mut materials,
        plan.materials.len(),
        "retained material facts",
    )?;
    materials.extend(plan.materials.iter().map(|material| MaterialPlacementFact {
        definition: material.definition,
        ordinal: material.ordinal,
        kind: material.kind,
        source_section: material.section.0,
        section_relative_offset: material.section_offset,
        material_offset: material.map_offset,
        byte_len: material.size,
        sha256: material.sha256,
    }));

    let mut relocations = Vec::new();
    reserve_exact(
        &mut relocations,
        plan.patches.len(),
        "retained relocation facts",
    )?;
    for patch in &plan.patches {
        let source = plan
            .definitions
            .iter()
            .find(|definition| definition.identity == patch.record.source())
            .expect("closed relocation source remains in the build plan");
        let definition_offset = usize::try_from(patch.record.offset())
            .map_err(|_| SafeArtifactLoadError::RelocationRange)?;
        let section_relative_offset = source
            .section_offset
            .checked_add(definition_offset)
            .ok_or(SafeArtifactLoadError::RelocationRange)?;
        relocations.push(RelocationPlacementFact {
            relocation: patch.record,
            source_section: source.section.0,
            section_relative_offset,
            text_offset: patch.map_offset,
            patched_bytes: patch.bytes,
        });
    }

    let relocation_field_bytes = plan
        .patches
        .len()
        .checked_mul(RELOCATION_FIELD_BYTES)
        .ok_or(SafeArtifactLoadError::RelocationRange)?;
    Ok(ArtifactLoadFacts {
        temporary_object_bytes: object_bytes,
        layout_scratch_peak_bytes: plan.scratch_peak_bytes,
        target_page_size: page_size,
        text: plan.text,
        material: plan.material,
        map_count: 1 + usize::from(plan.material.logical_bytes != 0),
        definition_count: plan.definitions.len(),
        material_count: plan.materials.len(),
        relocation_count: plan.patches.len(),
        relocation_field_bytes,
        text_protection: FinalMapProtection::ReadExecute,
        material_protection: (plan.material.logical_bytes != 0)
            .then_some(FinalMapProtection::ReadOnly),
        cache: TargetCacheDisposition::CoherentX86_64,
        pipeline: PipelineDisposition::ProcessWideSynchronized,
        platform_unwind: PlatformUnwindDisposition::NotRegisteredForProduct,
        unavailable_costs: UNAVAILABLE_LOAD_COSTS,
        sections: sections.into_boxed_slice(),
        definitions: definitions.into_boxed_slice(),
        materials: materials.into_boxed_slice(),
        relocations: relocations.into_boxed_slice(),
    })
}

fn seal_u64(value: usize, what: &'static str) -> Result<u64, SafeArtifactLoadError> {
    u64::try_from(value)
        .map_err(|_| TextArtifactDescriptorError::Overflow(what))
        .map_err(Into::into)
}

fn seal_u32(value: usize, what: &'static str) -> Result<u32, SafeArtifactLoadError> {
    u32::try_from(value)
        .map_err(|_| TextArtifactDescriptorError::Overflow(what))
        .map_err(Into::into)
}

fn seal_add(left: u64, right: u64, what: &'static str) -> Result<u64, SafeArtifactLoadError> {
    left.checked_add(right)
        .ok_or(TextArtifactDescriptorError::Overflow(what))
        .map_err(Into::into)
}

fn seal_payload_bytes<T>(len: usize, what: &'static str) -> Result<u64, SafeArtifactLoadError> {
    let bytes = len
        .checked_mul(size_of::<T>())
        .ok_or(TextArtifactDescriptorError::Overflow(what))?;
    seal_u64(bytes, what)
}

fn sealed_map_ledger(
    kind: ArtifactMapKind,
    layout: MapLayout,
    protection: FinalMapProtection,
) -> Result<TextArtifactMapLedger, SafeArtifactLoadError> {
    Ok(TextArtifactMapLedger::new(
        kind,
        seal_u64(layout.content_bytes, "map content bytes")?,
        seal_u64(layout.logical_bytes, "map logical bytes")?,
        seal_u64(layout.mapped_bytes, "map mapped bytes")?,
        seal_u64(layout.internal_padding_bytes, "map internal padding")?,
        seal_u64(layout.tail_padding_bytes, "map tail padding")?,
        seal_u32(layout.section_count, "map section count")?,
        protection,
    ))
}

fn exact_seal_scratch_peak_bytes(facts: &ArtifactLoadFacts) -> Result<u64, SafeArtifactLoadError> {
    let fact_inventory_bytes = [
        seal_payload_bytes::<SectionAlignmentFact>(
            facts.sections.len(),
            "temporary section facts",
        )?,
        seal_payload_bytes::<DefinitionPlacementFact>(
            facts.definitions.len(),
            "temporary definition facts",
        )?,
        seal_payload_bytes::<MaterialPlacementFact>(
            facts.materials.len(),
            "temporary material facts",
        )?,
        seal_payload_bytes::<RelocationPlacementFact>(
            facts.relocations.len(),
            "temporary relocation facts",
        )?,
    ]
    .into_iter()
    .try_fold(0_u64, |total, bytes| {
        seal_add(total, bytes, "temporary fact inventories")
    })?;
    [
        seal_u64(size_of::<ArtifactManifest>(), "manifest owner bytes")?,
        seal_u64(size_of::<ArtifactLoadFacts>(), "draft-facts owner bytes")?,
        seal_u64(
            size_of::<Vec<TextArtifactSection>>(),
            "section inventory owner bytes",
        )?,
        seal_u64(
            size_of::<Vec<TextArtifactDefinition>>(),
            "definition inventory owner bytes",
        )?,
        seal_u64(
            size_of::<Vec<TextArtifactMaterial>>(),
            "material inventory owner bytes",
        )?,
        seal_u64(
            size_of::<Vec<TextArtifactRelocation>>(),
            "relocation inventory owner bytes",
        )?,
        fact_inventory_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, bytes| {
        seal_add(total, bytes, "seal scratch peak bytes")
    })
}

#[allow(clippy::too_many_lines)]
fn draft_descriptor_parts(
    input: TextArtifactDescriptorInput,
    facts: &ArtifactLoadFacts,
    text_map: &TrackedMap<Mmap>,
) -> Result<TextArtifactDescriptorParts, SafeArtifactLoadError> {
    let text = sealed_map_ledger(ArtifactMapKind::Text, facts.text, facts.text_protection)?;
    let material = match facts.material_protection {
        Some(protection) => Some(sealed_map_ledger(
            ArtifactMapKind::Material,
            facts.material,
            protection,
        )?),
        None => None,
    };
    let material_logical = material.map_or(0, TextArtifactMapLedger::logical_bytes);
    let material_mapped = material.map_or(0, TextArtifactMapLedger::mapped_bytes);
    let material_padding = match material {
        Some(map) => seal_add(
            map.internal_padding_bytes(),
            map.tail_padding_bytes(),
            "material padding bytes",
        )?,
        None => 0,
    };
    let logical_bytes = seal_add(
        text.logical_bytes(),
        material_logical,
        "total logical bytes",
    )?;
    let mapped_bytes = seal_add(text.mapped_bytes(), material_mapped, "total mapped bytes")?;
    let text_padding = seal_add(
        text.internal_padding_bytes(),
        text.tail_padding_bytes(),
        "text padding bytes",
    )?;
    let padding_bytes = seal_add(text_padding, material_padding, "total padding bytes")?;
    let temporary_object_bytes = seal_u64(facts.temporary_object_bytes, "temporary object bytes")?;
    let build_scratch_peak_bytes =
        seal_u64(facts.layout_scratch_peak_bytes, "build scratch peak bytes")?;

    let mut sections = Vec::new();
    reserve_exact(
        &mut sections,
        facts.sections.len(),
        "sealed section inventory",
    )?;
    for (ordinal, section) in facts.sections.iter().enumerate() {
        sections.push(TextArtifactSection::new(
            TextArtifactSectionOrdinal::new(seal_u32(ordinal, "section ordinal")?),
            seal_u32(section.section, "source section index")?,
            section.map,
            seal_u64(section.map_offset, "section map offset")?,
            seal_u64(section.content_bytes, "section content bytes")?,
            seal_u64(section.requested, "requested section alignment")?,
            seal_u64(section.verified, "verified section alignment")?,
        ));
    }

    let mut definitions = Vec::new();
    reserve_exact(
        &mut definitions,
        facts.definitions.len(),
        "sealed definition inventory",
    )?;
    for (ordinal, (placement, manifest_definition)) in facts
        .definitions
        .iter()
        .zip(input.manifest().definitions())
        .enumerate()
    {
        definitions.push(TextArtifactDefinition::new(
            TextArtifactDefinitionOrdinal::new(seal_u32(ordinal, "definition ordinal")?),
            placement.identity,
            manifest_definition.entry_ordinal(),
            seal_u32(placement.source_section, "definition source section")?,
            seal_u64(
                placement.section_relative_offset,
                "definition section-relative offset",
            )?,
            seal_u64(placement.text_offset, "definition text offset")?,
            seal_u64(placement.code_size, "definition code size")?,
        ));
    }

    let mut materials = Vec::new();
    reserve_exact(
        &mut materials,
        facts.materials.len(),
        "sealed material inventory",
    )?;
    for placement in &facts.materials {
        let definition = facts
            .definitions
            .iter()
            .position(|definition| definition.identity == placement.definition)
            .ok_or(TextArtifactDescriptorError::MaterialInventory)?;
        materials.push(TextArtifactMaterial::new(
            TextArtifactDefinitionOrdinal::new(seal_u32(
                definition,
                "material definition ordinal",
            )?),
            placement.ordinal,
            placement.kind,
            seal_u32(placement.source_section, "material source section")?,
            seal_u64(
                placement.section_relative_offset,
                "material section-relative offset",
            )?,
            seal_u64(placement.material_offset, "material map offset")?,
            seal_u64(placement.byte_len, "material byte length")?,
        ));
    }

    let mut relocations = Vec::new();
    reserve_exact(
        &mut relocations,
        facts.relocations.len(),
        "sealed relocation inventory",
    )?;
    for (ordinal, placement) in facts.relocations.iter().enumerate() {
        let source = facts
            .definitions
            .iter()
            .position(|definition| definition.identity == placement.relocation.source())
            .ok_or(TextArtifactDescriptorError::RelocationInventory)?;
        let target = facts
            .definitions
            .iter()
            .position(|definition| definition.identity == placement.relocation.target())
            .ok_or(TextArtifactDescriptorError::RelocationInventory)?;
        let end = placement
            .text_offset
            .checked_add(RELOCATION_FIELD_BYTES)
            .ok_or(SafeArtifactLoadError::SealRelocationBytes {
                relocation: ordinal,
            })?;
        let actual: [u8; RELOCATION_FIELD_BYTES] = text_map
            .bytes()
            .get(placement.text_offset..end)
            .ok_or(SafeArtifactLoadError::SealRelocationBytes {
                relocation: ordinal,
            })?
            .try_into()
            .expect("the checked relocation slice has the exact field width");
        if actual != placement.patched_bytes {
            return Err(SafeArtifactLoadError::SealRelocationBytes {
                relocation: ordinal,
            });
        }
        relocations.push(TextArtifactRelocation::new(
            TextArtifactRelocationOrdinal::new(seal_u32(ordinal, "relocation ordinal")?),
            placement.relocation,
            TextArtifactDefinitionOrdinal::new(seal_u32(source, "relocation source ordinal")?),
            TextArtifactDefinitionOrdinal::new(seal_u32(target, "relocation target ordinal")?),
            seal_u32(placement.source_section, "relocation source section")?,
            seal_u64(
                placement.section_relative_offset,
                "relocation section-relative offset",
            )?,
            seal_u64(placement.text_offset, "relocation text offset")?,
            actual,
        ));
    }

    let canonical_descriptor_bytes =
        seal_u64(input.canonical_manifest_len(), "canonical descriptor bytes")?;
    let canonical_key_bytes = seal_u64(input.canonical_key_len(), "canonical key bytes")?;
    let section_inventory_bytes =
        seal_payload_bytes::<TextArtifactSection>(sections.len(), "section inventory bytes")?;
    let definition_inventory_bytes = seal_payload_bytes::<TextArtifactDefinition>(
        definitions.len(),
        "definition inventory bytes",
    )?;
    let material_inventory_bytes =
        seal_payload_bytes::<TextArtifactMaterial>(materials.len(), "material inventory bytes")?;
    let relocation_inventory_bytes = seal_payload_bytes::<TextArtifactRelocation>(
        relocations.len(),
        "relocation inventory bytes",
    )?;
    let inventory_bytes = [
        section_inventory_bytes,
        definition_inventory_bytes,
        material_inventory_bytes,
        relocation_inventory_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, bytes| {
        seal_add(total, bytes, "retained inventory bytes")
    })?;
    let schema_owner_bytes = seal_u64(
        size_of::<TextArtifactDescriptor>(),
        "descriptor owner bytes",
    )?;
    let concrete_owner_bytes = size_of::<TextArtifact>()
        .checked_sub(size_of::<TextArtifactDescriptor>())
        .ok_or(TextArtifactDescriptorError::Overflow(
            "concrete owner bytes",
        ))?;
    let concrete_owner_bytes = seal_u64(concrete_owner_bytes, "concrete owner bytes")?;
    let retained_schema_bytes =
        seal_add(schema_owner_bytes, inventory_bytes, "retained schema bytes")?;
    let retained_heap_bytes = [
        canonical_descriptor_bytes,
        canonical_key_bytes,
        retained_schema_bytes,
        concrete_owner_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, bytes| {
        seal_add(total, bytes, "retained heap bytes")
    })?;
    let retained_requested_bytes = seal_add(
        mapped_bytes,
        retained_heap_bytes,
        "retained requested bytes",
    )?;

    let seal_scratch_peak_bytes = exact_seal_scratch_peak_bytes(facts)?;
    let build_phase_peak = seal_add(
        temporary_object_bytes,
        build_scratch_peak_bytes,
        "build phase peak bytes",
    )?;
    let transient_peak_bytes = build_phase_peak.max(seal_scratch_peak_bytes);
    let ledger = TextArtifactLedger::new(
        seal_u64(facts.target_page_size, "target page size")?,
        text,
        material,
        logical_bytes,
        mapped_bytes,
        padding_bytes,
        canonical_descriptor_bytes,
        canonical_key_bytes,
        section_inventory_bytes,
        definition_inventory_bytes,
        material_inventory_bytes,
        relocation_inventory_bytes,
        schema_owner_bytes,
        concrete_owner_bytes,
        retained_schema_bytes,
        retained_heap_bytes,
        retained_requested_bytes,
        TextArtifactSourceMapDisposition::AbsentForProduct,
        0,
        seal_u64(facts.material.content_bytes, "material bytes")?,
        seal_u64(facts.relocation_field_bytes, "relocation field bytes")?,
        temporary_object_bytes,
        build_scratch_peak_bytes,
        seal_scratch_peak_bytes,
        transient_peak_bytes,
        facts.cache,
        facts.pipeline,
        facts.platform_unwind,
        0,
        facts.unavailable_costs,
    );

    Ok(TextArtifactDescriptorParts {
        input,
        ledger,
        sections,
        definitions,
        materials,
        relocations,
    })
}

fn revalidate_sealed_relocation_bytes(
    text: &TrackedMap<Mmap>,
    relocations: &[TextArtifactRelocation],
) -> Result<(), SafeArtifactLoadError> {
    for (index, relocation) in relocations.iter().copied().enumerate() {
        let offset = usize::try_from(relocation.text_offset())
            .map_err(|_| SafeArtifactLoadError::SealRelocationBytes { relocation: index })?;
        let end = offset
            .checked_add(RELOCATION_FIELD_BYTES)
            .ok_or(SafeArtifactLoadError::SealRelocationBytes { relocation: index })?;
        let actual = text
            .bytes()
            .get(offset..end)
            .ok_or(SafeArtifactLoadError::SealRelocationBytes { relocation: index })?;
        if actual != relocation.patched_bytes() {
            return Err(SafeArtifactLoadError::SealRelocationBytes { relocation: index });
        }
    }
    Ok(())
}

fn physical_join_error(fact: &'static str) -> SafeArtifactLoadError {
    SafeArtifactLoadError::PhysicalJoin { fact }
}

fn map_ledger_joins(
    ledger: TextArtifactMapLedger,
    facts: MapLayout,
    map: &TrackedMap<Mmap>,
    expected_kind: ArtifactMapKind,
) -> bool {
    ledger.kind() == expected_kind
        && usize::try_from(ledger.content_bytes()) == Ok(facts.content_bytes)
        && usize::try_from(ledger.logical_bytes()) == Ok(facts.logical_bytes)
        && usize::try_from(ledger.mapped_bytes()) == Ok(facts.mapped_bytes)
        && usize::try_from(ledger.internal_padding_bytes()) == Ok(facts.internal_padding_bytes)
        && usize::try_from(ledger.tail_padding_bytes()) == Ok(facts.tail_padding_bytes)
        && usize::try_from(ledger.section_count()) == Ok(facts.section_count)
        && map.kind == expected_kind
        && map.bytes().len() == facts.logical_bytes
        && map.mapped_bytes == facts.mapped_bytes
}

fn revalidate_material_bytes(
    descriptor: &TextArtifactDescriptor,
    facts: &ArtifactLoadFacts,
    material_map: Option<&TrackedMap<Mmap>>,
) -> Result<(), SafeArtifactLoadError> {
    if descriptor.materials().is_empty() {
        return if material_map.is_none() {
            Ok(())
        } else {
            Err(physical_join_error("unexpected material map"))
        };
    }
    let map = material_map.ok_or_else(|| physical_join_error("missing material map"))?;
    for (material, expected) in descriptor.materials().iter().copied().zip(&facts.materials) {
        let offset = usize::try_from(material.material_offset())
            .map_err(|_| physical_join_error("material offset"))?;
        let len = usize::try_from(material.byte_len())
            .map_err(|_| physical_join_error("material extent"))?;
        let end = offset
            .checked_add(len)
            .ok_or_else(|| physical_join_error("material extent"))?;
        let bytes = map
            .bytes()
            .get(offset..end)
            .ok_or_else(|| physical_join_error("material map bytes"))?;
        let actual: [u8; 32] = Sha256::digest(bytes).into();
        if actual != expected.sha256 {
            return Err(physical_join_error("material digest"));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn validate_physical_join(
    descriptor: &TextArtifactDescriptor,
    facts: &ArtifactLoadFacts,
    text: &TrackedMap<Mmap>,
    material: Option<&TrackedMap<Mmap>>,
) -> Result<(), SafeArtifactLoadError> {
    let ledger = descriptor.ledger();
    if usize::try_from(ledger.target_page_size()) != Ok(facts.target_page_size)
        || !map_ledger_joins(ledger.text(), facts.text, text, ArtifactMapKind::Text)
    {
        return Err(physical_join_error("text layout or physical map"));
    }
    let expected_seal_scratch_peak = exact_seal_scratch_peak_bytes(facts)?;
    if usize::try_from(ledger.temporary_object_bytes()) != Ok(facts.temporary_object_bytes)
        || usize::try_from(ledger.build_scratch_peak_bytes()) != Ok(facts.layout_scratch_peak_bytes)
        || ledger.seal_scratch_peak_bytes() != expected_seal_scratch_peak
        || usize::try_from(ledger.material_bytes()) != Ok(facts.material.content_bytes)
        || usize::try_from(ledger.relocation_bytes()) != Ok(facts.relocation_field_bytes)
        || ledger.cache() != facts.cache
        || ledger.pipeline() != facts.pipeline
        || ledger.platform_unwind() != facts.platform_unwind
        || ledger.unavailable_costs() != &facts.unavailable_costs
        || facts.map_count != 1 + usize::from(material.is_some())
        || facts.definition_count != descriptor.definitions().len()
        || facts.material_count != descriptor.materials().len()
        || facts.relocation_count != descriptor.relocations().len()
    {
        return Err(physical_join_error("immutable ledger facts"));
    }
    match (ledger.material(), facts.material_protection, material) {
        (Some(declared), Some(_), Some(actual))
            if map_ledger_joins(declared, facts.material, actual, ArtifactMapKind::Material) => {}
        (None, None, None) if facts.material == MapLayout::absent() => {}
        _ => return Err(physical_join_error("material layout or physical map")),
    }
    if descriptor.sections().len() != facts.sections.len()
        || descriptor
            .sections()
            .iter()
            .zip(&facts.sections)
            .any(|(declared, actual)| {
                usize::try_from(declared.source_section()) != Ok(actual.section)
                    || declared.map() != actual.map
                    || usize::try_from(declared.map_offset()) != Ok(actual.map_offset)
                    || usize::try_from(declared.content_bytes()) != Ok(actual.content_bytes)
                    || usize::try_from(declared.requested_alignment()) != Ok(actual.requested)
                    || usize::try_from(declared.verified_alignment()) != Ok(actual.verified)
            })
    {
        return Err(physical_join_error("section coordinates"));
    }
    if descriptor.definitions().len() != facts.definitions.len()
        || descriptor
            .definitions()
            .iter()
            .zip(&facts.definitions)
            .any(|(declared, actual)| {
                declared.identity() != actual.identity
                    || usize::try_from(declared.source_section()) != Ok(actual.source_section)
                    || usize::try_from(declared.section_relative_offset())
                        != Ok(actual.section_relative_offset)
                    || usize::try_from(declared.text_offset()) != Ok(actual.text_offset)
                    || usize::try_from(declared.code_size()) != Ok(actual.code_size)
            })
    {
        return Err(physical_join_error("definition coordinates"));
    }
    if descriptor.materials().len() != facts.materials.len()
        || descriptor
            .materials()
            .iter()
            .zip(&facts.materials)
            .any(|(declared, actual)| {
                facts
                    .definitions
                    .get(declared.definition().get() as usize)
                    .is_none_or(|definition| definition.identity != actual.definition)
                    || declared.ordinal() != actual.ordinal
                    || declared.kind() != actual.kind
                    || usize::try_from(declared.source_section()) != Ok(actual.source_section)
                    || usize::try_from(declared.section_relative_offset())
                        != Ok(actual.section_relative_offset)
                    || usize::try_from(declared.material_offset()) != Ok(actual.material_offset)
                    || usize::try_from(declared.byte_len()) != Ok(actual.byte_len)
            })
    {
        return Err(physical_join_error("material coordinates"));
    }
    if descriptor.relocations().len() != facts.relocations.len()
        || descriptor
            .relocations()
            .iter()
            .zip(&facts.relocations)
            .any(|(declared, actual)| {
                declared.relocation() != actual.relocation
                    || usize::try_from(declared.source_section()) != Ok(actual.source_section)
                    || usize::try_from(declared.section_relative_offset())
                        != Ok(actual.section_relative_offset)
                    || usize::try_from(declared.text_offset()) != Ok(actual.text_offset)
                    || declared.patched_bytes() != actual.patched_bytes
            })
    {
        return Err(physical_join_error("relocation coordinates or bytes"));
    }
    let expected_concrete_owner = size_of::<TextArtifact>()
        .checked_sub(size_of::<TextArtifactDescriptor>())
        .ok_or_else(|| physical_join_error("concrete owner extent"))?;
    if usize::try_from(ledger.concrete_owner_bytes()) != Ok(expected_concrete_owner) {
        return Err(physical_join_error("concrete owner extent"));
    }
    revalidate_sealed_relocation_bytes(text, descriptor.relocations())?;
    revalidate_material_bytes(descriptor, facts, material)
}

fn seal_artifact_draft_with_join_mutation(
    draft: UnpublishedArtifactDraft,
    mutate: impl FnOnce(&mut TextArtifactDescriptorParts),
    mutate_join: impl FnOnce(&mut TrackedMap<Mmap>, Option<&mut TrackedMap<Mmap>>),
) -> Result<Arc<TextArtifact>, SafeArtifactLoadError> {
    let seal_scratch = TrackedScratchOwner::new(draft.final_owner.accounting.clone());
    let UnpublishedArtifactDraft {
        manifest,
        facts,
        mut text,
        mut material,
        final_owner,
    } = draft;
    let input = TextArtifactDescriptorInput::from_manifest(manifest);
    let mut parts = draft_descriptor_parts(input, &facts, &text)?;
    mutate(&mut parts);
    let TextArtifactDescriptorParts {
        input,
        ledger,
        sections,
        definitions,
        materials,
        relocations,
    } = parts;
    let descriptor = TextArtifactDescriptor::try_new(
        input,
        ledger,
        sections.into_boxed_slice(),
        definitions.into_boxed_slice(),
        materials.into_boxed_slice(),
        relocations.into_boxed_slice(),
    )?;
    let original_text_mapped_bytes = text.mapped_bytes;
    let original_material_mapped_bytes = material.as_ref().map(|map| map.mapped_bytes);
    mutate_join(&mut text, material.as_mut());
    let join = validate_physical_join(&descriptor, &facts, &text, material.as_ref());
    text.mapped_bytes = original_text_mapped_bytes;
    if let (Some(map), Some(mapped_bytes)) = (material.as_mut(), original_material_mapped_bytes) {
        map.mapped_bytes = mapped_bytes;
    }
    join?;
    #[cfg(feature = "scoped-term-control-jit")]
    let term_commitment = if descriptor.product()
        == dreamvm_native_code::NativeExecutionProduct::ScopedTermControlAbi30
    {
        let key = dreamvm_native_code::PersistentArtifactKey::decode_canonical(
            descriptor.canonical_key(),
        )
        .map_err(|_| SafeArtifactLoadError::TermProductCommitment)?;
        Some(
            key.scoped_term_control_fingerprints()
                .map_err(|_| SafeArtifactLoadError::TermProductCommitment)?,
        )
    } else {
        None
    };
    let artifact = Arc::new(TextArtifact {
        #[cfg(feature = "canonical-run-jit")]
        canonical_run_commitment: None,
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_commitment: None,
        machine_child_commitment: None,
        #[cfg(feature = "scoped-term-control-jit")]
        term_commitment,
        descriptor,
        text,
        material,
        final_owner,
    });
    drop(seal_scratch);
    Ok(artifact)
}

fn seal_artifact_draft_with(
    draft: UnpublishedArtifactDraft,
    mutate: impl FnOnce(&mut TextArtifactDescriptorParts),
) -> Result<Arc<TextArtifact>, SafeArtifactLoadError> {
    seal_artifact_draft_with_join_mutation(draft, mutate, |_, _| {})
}

fn seal_artifact_draft(
    draft: UnpublishedArtifactDraft,
) -> Result<Arc<TextArtifact>, SafeArtifactLoadError> {
    seal_artifact_draft_with(draft, |_| {})
}

fn load_static_module_artifact(
    artifact: StaticModuleArtifact,
    accounting: &ArtifactAccountingScope,
) -> Result<Arc<TextArtifact>, SafeArtifactLoadError> {
    let (object, manifest) = artifact.into_parts();
    let draft = load_parts_with_hooks(object, manifest, &ProductionHooks { accounting })?;
    seal_artifact_draft(draft)
}

/// Concrete internal physical loading refusal, retaining the original typed cause.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub(super) struct StoreArtifactLoadError {
    error: SafeArtifactLoadError,
}

pub(super) fn load_static_module_artifact_for_store(
    artifact: StaticModuleArtifact,
    accounting: &ArtifactAccountingScope,
) -> Result<Arc<TextArtifact>, StoreArtifactLoadError> {
    let error = match artifact.manifest().key().dimensions().product {
        NativeExecutionProduct::ScopedTransactionAbi35 => {
            Some(SafeArtifactLoadError::TransactionProductCommitment)
        }
        NativeExecutionProduct::CanonicalRunAbi36 => {
            Some(SafeArtifactLoadError::CanonicalRunProductCommitment)
        }
        _ => None,
    };
    if let Some(error) = error {
        return Err(StoreArtifactLoadError { error });
    }
    load_static_module_artifact(artifact, accounting)
        .map_err(|error| StoreArtifactLoadError { error })
}

#[cfg(feature = "canonical-run-jit")]
pub(super) fn load_canonical_run_artifact_for_store(
    artifact: StaticModuleArtifact,
    proof: crate::compiler::canonical_run_text_provider::CanonicalRunObjectProof,
    accounting: &ArtifactAccountingScope,
) -> Result<Arc<TextArtifact>, StoreArtifactLoadError> {
    if artifact.manifest().key().dimensions().product != NativeExecutionProduct::CanonicalRunAbi36
        || !proof.matches(&artifact)
    {
        return Err(StoreArtifactLoadError {
            error: SafeArtifactLoadError::CanonicalRunProductCommitment,
        });
    }
    let commitment = proof.commitment();
    let mut loaded = load_static_module_artifact(artifact, accounting)
        .map_err(|error| StoreArtifactLoadError { error })?;
    let sealed = Arc::get_mut(&mut loaded).ok_or(StoreArtifactLoadError {
        error: SafeArtifactLoadError::CanonicalRunProductCommitment,
    })?;
    sealed.canonical_run_commitment = Some(commitment);
    Ok(loaded)
}

#[cfg(feature = "scoped-transaction-jit")]
pub(super) fn load_transaction_artifact_for_store(
    artifact: StaticModuleArtifact,
    proof: crate::compiler::transaction_text_provider::TransactionObjectProof,
    accounting: &ArtifactAccountingScope,
) -> Result<Arc<TextArtifact>, StoreArtifactLoadError> {
    if artifact.manifest().key().dimensions().product
        != NativeExecutionProduct::ScopedTransactionAbi35
        || !proof.matches(&artifact)
    {
        return Err(StoreArtifactLoadError {
            error: SafeArtifactLoadError::TransactionProductCommitment,
        });
    }
    let commitment = proof.commitment();
    let mut loaded = load_static_module_artifact(artifact, accounting)
        .map_err(|error| StoreArtifactLoadError { error })?;
    let sealed = Arc::get_mut(&mut loaded).ok_or(StoreArtifactLoadError {
        error: SafeArtifactLoadError::TransactionProductCommitment,
    })?;
    sealed.transaction_commitment = Some(commitment);
    Ok(loaded)
}

pub(super) fn load_machine_child_artifact_for_store(
    artifact: StaticModuleArtifact,
    proof: crate::compiler::integer_machine_child_proof::IntegerMachineChildObjectProof,
    accounting: &ArtifactAccountingScope,
) -> Result<Arc<TextArtifact>, StoreArtifactLoadError> {
    if artifact.manifest().key().dimensions().product
        != crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT
        || !proof.matches(&artifact)
    {
        return Err(StoreArtifactLoadError {
            error: SafeArtifactLoadError::IntegerProductCommitment,
        });
    }
    let commitment = proof.commitment();
    let mut loaded = load_static_module_artifact_for_store(artifact, accounting)?;
    let sealed = Arc::get_mut(&mut loaded).ok_or(StoreArtifactLoadError {
        error: SafeArtifactLoadError::IntegerProductCommitment,
    })?;
    sealed.machine_child_commitment = Some(commitment);
    Ok(loaded)
}

fn budget_accounting_observation(
    snapshot: ArtifactAccountingSnapshot,
) -> TextArtifactAccountingObservation {
    TextArtifactAccountingObservation {
        load_attempts: snapshot.load_attempts,
        build_failures: snapshot.build_failures,
        successful_loads: snapshot.successful_loads,
        drafts_constructed: snapshot.drafts_constructed,
        object_bytes_received: snapshot.object_bytes_received,
        object_bytes_retired: snapshot.object_bytes_retired,
        scratch_owners_received: snapshot.scratch_owners_received,
        scratch_owners_retired: snapshot.scratch_owners_retired,
        maps_created: snapshot.maps_created,
        mapped_bytes_created: snapshot.mapped_bytes_created,
        relocation_writes: snapshot.relocation_writes,
        final_owner_drops: snapshot.final_owner_drops,
        proven_map_drop_completions: snapshot.proven_map_drop_completions,
        proven_mapped_bytes_retired: snapshot.proven_mapped_bytes_retired,
        unconfirmed_map_reclaims: snapshot.unconfirmed_map_reclaims,
        unconfirmed_mapped_bytes: snapshot.unconfirmed_mapped_bytes,
        contained_dependency_unwinds: snapshot.contained_dependency_unwinds,
        saturated: snapshot.saturated,
    }
}

fn budget_map_observation(ledger: TextArtifactMapLedger) -> TextArtifactMapBudgetObservation {
    TextArtifactMapBudgetObservation {
        content_bytes: ledger.content_bytes(),
        logical_bytes: ledger.logical_bytes(),
        mapped_bytes: ledger.mapped_bytes(),
        internal_padding_bytes: ledger.internal_padding_bytes(),
        tail_padding_bytes: ledger.tail_padding_bytes(),
        section_count: ledger.section_count(),
        protection: ledger.protection(),
    }
}

const fn budget_failure_map_extent(layout: MapLayout) -> TextArtifactFailureMapExtent {
    TextArtifactFailureMapExtent {
        content_bytes: layout.content_bytes as u64,
        logical_bytes: layout.logical_bytes as u64,
        mapped_bytes: layout.mapped_bytes as u64,
        internal_padding_bytes: layout.internal_padding_bytes as u64,
        tail_padding_bytes: layout.tail_padding_bytes as u64,
        section_count: layout.section_count as u64,
    }
}

fn budget_p2_failure_witness(facts: &ArtifactLoadFacts) -> TextArtifactP2FailureWitness {
    TextArtifactP2FailureWitness {
        object_bytes: facts.temporary_object_bytes as u64,
        text: budget_failure_map_extent(facts.text),
        material: (facts.material.logical_bytes != 0)
            .then(|| budget_failure_map_extent(facts.material)),
        planned_relocation_count: facts.relocation_count as u64,
    }
}

pub(super) fn budget_actuals(artifact: &TextArtifact) -> TextArtifactBudgetActuals {
    let ledger = artifact.descriptor.ledger();
    let maximum_requested_alignment = artifact
        .descriptor
        .sections()
        .iter()
        .map(|section| section.requested_alignment())
        .max();
    let maximum_verified_alignment = artifact
        .descriptor
        .sections()
        .iter()
        .map(|section| section.verified_alignment())
        .max();
    TextArtifactBudgetActuals {
        object_bytes: ledger.temporary_object_bytes(),
        definition_count: u64::try_from(artifact.descriptor.definitions().len())
            .expect("validated text-artifact definition count fits u64"),
        material_count: u64::try_from(artifact.descriptor.materials().len())
            .expect("validated text-artifact material count fits u64"),
        relocation_count: u64::try_from(artifact.descriptor.relocations().len())
            .expect("validated text-artifact relocation count fits u64"),
        text: budget_map_observation(ledger.text()),
        material: ledger.material().map(budget_map_observation),
        logical_bytes: ledger.logical_bytes(),
        mapped_bytes: ledger.mapped_bytes(),
        padding_bytes: ledger.padding_bytes(),
        metadata: TextArtifactMetadataBudgetObservation {
            canonical_descriptor_bytes: ledger.canonical_descriptor_bytes(),
            canonical_key_bytes: ledger.canonical_key_bytes(),
            section_inventory_bytes: ledger.section_inventory_bytes(),
            definition_inventory_bytes: ledger.definition_inventory_bytes(),
            material_inventory_bytes: ledger.material_inventory_bytes(),
            relocation_inventory_bytes: ledger.relocation_inventory_bytes(),
            schema_owner_bytes: ledger.schema_owner_bytes(),
            concrete_owner_bytes: ledger.concrete_owner_bytes(),
            retained_schema_bytes: ledger.retained_schema_bytes(),
            retained_heap_bytes: ledger.retained_heap_bytes(),
            source_map_bytes: ledger.source_map_bytes(),
            platform_unwind_bytes: ledger.platform_unwind_bytes(),
        },
        retained_requested_bytes: ledger.retained_requested_bytes(),
        material_payload_bytes: ledger.material_bytes(),
        relocation_field_bytes: ledger.relocation_bytes(),
        p1_build_scratch_peak_bytes: ledger.build_scratch_peak_bytes(),
        p2_seal_scratch_peak_bytes: ledger.seal_scratch_peak_bytes(),
        transient_peak_bytes: ledger.transient_peak_bytes(),
        target_page_size: ledger.target_page_size(),
        section_count: u64::try_from(artifact.descriptor.sections().len())
            .expect("validated text-artifact section count fits u64"),
        maximum_requested_alignment,
        maximum_verified_alignment,
        section_alignments_verified: artifact.descriptor.sections().iter().all(|section| {
            section.requested_alignment() == section.verified_alignment()
                && section.requested_alignment() <= ledger.target_page_size()
        }),
        seal_completed: true,
        cache: ledger.cache(),
        pipeline: ledger.pipeline(),
        source_map: ledger.source_map(),
        platform_unwind: ledger.platform_unwind(),
        unavailable_costs: *ledger.unavailable_costs(),
    }
}

pub(super) fn text_artifact_digest(
    artifact: &TextArtifact,
) -> dreamvm_native_code::ArtifactKeyDigest {
    artifact.descriptor.artifact()
}

/// Traverse the real P1 load, P2 seal, and final-owner drop without letting
/// the artifact or either mapping escape the diagnostic.
pub(super) fn observe_static_module_artifact_budget(
    artifact: StaticModuleArtifact,
) -> TextArtifactLoaderBudgetObservation {
    let accounting = ArtifactAccountingScope::new();
    let (object, manifest) = artifact.into_parts();
    let p1_witness = BudgetP1WitnessScope::new(object.len());
    let draft = match load_parts_with_hooks(
        object,
        manifest,
        &BudgetHooks {
            accounting: &accounting,
            p1_witness: &p1_witness,
            #[cfg(test)]
            fail_stage: None,
        },
    ) {
        Ok(draft) => draft,
        Err(error) => {
            return TextArtifactLoaderBudgetObservation {
                actuals: None,
                accounting_while_live: None,
                accounting_after_drop: budget_accounting_observation(accounting.snapshot()),
                failure: Some(TextArtifactBudgetFailure {
                    stage: TextArtifactBudgetFailureStage::P1Load,
                    detail: error.to_string(),
                }),
                failure_witness: Some(TextArtifactBudgetFailureWitness::P1Load(
                    p1_witness.snapshot(),
                )),
            };
        }
    };
    let p2_witness = budget_p2_failure_witness(&draft.facts);
    let artifact = match seal_artifact_draft(draft) {
        Ok(artifact) => artifact,
        Err(error) => {
            return TextArtifactLoaderBudgetObservation {
                actuals: None,
                accounting_while_live: None,
                accounting_after_drop: budget_accounting_observation(accounting.snapshot()),
                failure: Some(TextArtifactBudgetFailure {
                    stage: TextArtifactBudgetFailureStage::P2Seal,
                    detail: error.to_string(),
                }),
                failure_witness: Some(TextArtifactBudgetFailureWitness::P2Seal(p2_witness)),
            };
        }
    };
    let actuals = budget_actuals(&artifact);
    let accounting_while_live = budget_accounting_observation(accounting.snapshot());
    drop(artifact);
    TextArtifactLoaderBudgetObservation {
        actuals: Some(actuals),
        accounting_while_live: Some(accounting_while_live),
        accounting_after_drop: budget_accounting_observation(accounting.snapshot()),
        failure: None,
        failure_witness: None,
    }
}

#[allow(clippy::too_many_lines)]
fn load_parts_with_hooks(
    object: Vec<u8>,
    manifest: ArtifactManifest,
    hooks: &impl LoaderHooks,
) -> Result<UnpublishedArtifactDraft, SafeArtifactLoadError> {
    let accounting = hooks.accounting_scope().clone();
    let mut attempt = LoadAttempt::begin(accounting.clone(), object.len());
    let object_len = object.len();
    let object = TemporaryObject::new(accounting.clone(), object);
    let build_scratch = TrackedScratchOwner::new(accounting.clone());

    manifest.validate_object(&object)?;
    match manifest.key().dimensions().product {
        NativeExecutionProduct::LegacyOwningAbi12 => {}
        crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT => {
            use crate::execution_word_lowering::entry_adapter::{
                integer_provider_layout_fingerprint, integer_provider_requirements,
            };
            let (_, layout) = manifest
                .key()
                .execution_word_integer_fingerprints()
                .map_err(|_| SafeArtifactLoadError::IntegerProductCommitment)?;
            if layout != integer_provider_layout_fingerprint()
                || manifest.abi() != integer_provider_requirements()
            {
                return Err(SafeArtifactLoadError::IntegerProductCommitment);
            }
        }
        NativeExecutionProduct::CanonicalRunAbi36 => {
            #[cfg(feature = "canonical-run-jit")]
            {
                use crate::execution_word_lowering::canonical_run_entry_adapter::{
                    canonical_run_provider_layout_fingerprint, canonical_run_provider_requirements,
                };
                let (_, layout) = manifest
                    .key()
                    .canonical_run_fingerprints()
                    .map_err(|_| SafeArtifactLoadError::CanonicalRunProductCommitment)?;
                if layout != canonical_run_provider_layout_fingerprint()
                    || manifest.abi() != canonical_run_provider_requirements()
                {
                    return Err(SafeArtifactLoadError::CanonicalRunProductCommitment);
                }
            }
            #[cfg(not(feature = "canonical-run-jit"))]
            return Err(SafeArtifactLoadError::CanonicalRunProductCommitment);
        }
        NativeExecutionProduct::ScopedTransactionAbi35 => {
            #[cfg(feature = "scoped-transaction-jit")]
            {
                use crate::execution_word_lowering::transaction_entry_adapter::{
                    transaction_provider_layout_fingerprint, transaction_provider_requirements,
                };
                let (_, layout) = manifest
                    .key()
                    .scoped_transaction_fingerprints()
                    .map_err(|_| SafeArtifactLoadError::TransactionProductCommitment)?;
                if layout != transaction_provider_layout_fingerprint()
                    || manifest.abi() != transaction_provider_requirements()
                {
                    return Err(SafeArtifactLoadError::TransactionProductCommitment);
                }
            }
            #[cfg(not(feature = "scoped-transaction-jit"))]
            return Err(SafeArtifactLoadError::TransactionProductCommitment);
        }
        NativeExecutionProduct::ScopedTermControlAbi30 => {
            use crate::execution_word_lowering::term_entry_adapter::{
                term_provider_layout_fingerprint, term_provider_requirements,
            };
            let (_, layout) = manifest
                .key()
                .scoped_term_control_fingerprints()
                .map_err(|_| SafeArtifactLoadError::TermProductCommitment)?;
            if layout != term_provider_layout_fingerprint()
                || manifest.abi() != term_provider_requirements()
            {
                return Err(SafeArtifactLoadError::TermProductCommitment);
            }
        }
    }
    if manifest.key().dimensions().target != TargetSpec::baseline_x86_64_linux() {
        return Err(SafeArtifactLoadError::UnsupportedTarget);
    }
    ensure_supported_host()?;

    let (mut plan, page_size) = build_plan(&object, &manifest, || hooks.target_page_size())?;
    let mut text = hooks.create_map(ArtifactMapKind::Text, plan.text)?;
    hooks.checkpoint(
        LoadStage::TextMapCreated,
        writable_observation(Some(&text), None),
    )?;
    let mut material = if plan.material.logical_bytes == 0 {
        None
    } else {
        let map = hooks.create_map(ArtifactMapKind::Material, plan.material)?;
        hooks.checkpoint(
            LoadStage::MaterialMapCreated,
            writable_observation(Some(&text), Some(&map)),
        )?;
        Some(map)
    };

    validate_actual_alignments(
        &mut plan,
        text.base(),
        material.as_ref().map(TrackedMap::base),
        page_size,
    )?;
    hooks.actual_alignments_validated(
        text.observation(ObservedProtection::Writable),
        material
            .as_ref()
            .map(|map| map.observation(ObservedProtection::Writable)),
        &plan.sections,
        page_size,
    )?;
    hooks.checkpoint(
        LoadStage::ActualAlignmentsValidated,
        writable_observation(Some(&text), material.as_ref()),
    )?;

    copy_sections(&object, &plan, &mut text, material.as_mut(), hooks)?;
    apply_relocations(&plan, &mut text, material.as_ref(), hooks)?;

    let material = if let Some(material) = material {
        hooks.checkpoint(
            LoadStage::BeforeMaterialSeal,
            writable_observation(Some(&text), Some(&material)),
        )?;
        let material = hooks.seal_material(material)?;
        hooks.checkpoint(
            LoadStage::MaterialSealed,
            material_sealed_observation(&text, Some(&material)),
        )?;
        Some(material)
    } else {
        None
    };
    hooks.checkpoint(
        LoadStage::BeforeTextSeal,
        material_sealed_observation(&text, material.as_ref()),
    )?;
    let text = hooks.seal_text(text)?;
    hooks.checkpoint(
        LoadStage::TextSealed,
        sealed_observation(&text, material.as_ref()),
    )?;

    let cache = TargetCacheDisposition::CoherentX86_64;
    hooks.checkpoint(
        LoadStage::CacheDispositionRecorded,
        sealed_observation(&text, material.as_ref()),
    )?;
    hooks.synchronize_pipeline()?;
    hooks.checkpoint(
        LoadStage::PipelineSynchronized,
        sealed_observation(&text, material.as_ref()),
    )?;

    let facts = draft_facts(object_len, page_size, &plan)?;
    debug_assert_eq!(facts.cache, cache);
    drop(plan);
    drop(object);
    drop(build_scratch);
    hooks.checkpoint(
        LoadStage::ScratchRetired,
        sealed_observation(&text, material.as_ref()),
    )?;

    let draft = UnpublishedArtifactDraft {
        manifest,
        facts,
        text,
        material,
        final_owner: FinalOwnerTerminal {
            accounting: accounting.clone(),
        },
    };
    // Physical draft construction is distinct from successful load return.
    // Record it before the fallible checkpoint so an injected terminal still
    // conserves one constructed draft into one final-owner drop.
    accounting.record_draft_construction();
    hooks.checkpoint(
        LoadStage::DraftConstructed,
        sealed_observation(&draft.text, draft.material.as_ref()),
    )?;
    attempt.succeed(&draft.facts);
    Ok(draft)
}

#[cfg(test)]
pub(super) fn load_test_artifact_roles(
    artifact: StaticModuleArtifact,
    fixture: &str,
) -> Vec<dreamvm_native_code::NativeFunctionRole> {
    let accounting = ArtifactAccountingScope::new();
    let artifact = load_static_module_artifact(artifact, &accounting).unwrap_or_else(|error| {
        panic!(
            "canonical ObjectModule role fixture {fixture} must pass the private loader: {error:?}"
        )
    });
    artifact
        .descriptor
        .definitions()
        .iter()
        .map(|definition| definition.identity().role())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;
    use dreamvm_native_code::{ArtifactObjectIdentity, PersistentArtifactKey, RuntimeIdentity};
    use object::{Object as _, ObjectSection as _, ObjectSymbol as _};

    use super::*;

    fn runtime_identity(bif_table: &BifTable) -> RuntimeIdentity {
        RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(bif_table)
                .expect("test BIF inventory is dense"),
        }
    }

    fn key_for_source(source: dreamvm_ir::BeamSourceIdentity) -> PersistentArtifactKey {
        let bif_table = BifTable::new();
        crate::compiler::static_artifact_key(source, runtime_identity(&bif_table))
            .expect("real fixture source admits the production artifact key")
    }

    fn emit_fixture(name: &str) -> StaticModuleArtifact {
        let bif_table = BifTable::new();
        let beam = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed fixture parses");
        let module = lower(&beam, &bif_table).expect("committed fixture lowers");
        let key = key_for_source(module.metadata.source_identity);
        crate::compiler::emit_static_module_artifact(&module, &key, &bif_table)
            .expect("fixture artifact emits")
            .expect("fixture contains an admitted native definition")
    }

    fn mixed_fixture() -> StaticModuleArtifact {
        static ARTIFACT: OnceLock<StaticModuleArtifact> = OnceLock::new();
        ARTIFACT
            .get_or_init(|| emit_fixture("jit_shared_callout_literals"))
            .clone()
    }

    fn material_free_fixture() -> StaticModuleArtifact {
        static ARTIFACT: OnceLock<StaticModuleArtifact> = OnceLock::new();
        ARTIFACT.get_or_init(|| emit_fixture("rec_mutual")).clone()
    }

    fn injected_budget_p1_failure(
        artifact: StaticModuleArtifact,
        fail_stage: Option<LoadStage>,
        corrupt_object: bool,
    ) -> (
        TextArtifactP1FailureWitness,
        TextArtifactAccountingObservation,
    ) {
        let accounting = ArtifactAccountingScope::new();
        let (mut object, manifest) = artifact.into_parts();
        if corrupt_object {
            object[0] ^= 1;
        }
        let witness = BudgetP1WitnessScope::new(object.len());
        let error = load_parts_with_hooks(
            object,
            manifest,
            &BudgetHooks {
                accounting: &accounting,
                p1_witness: &witness,
                fail_stage,
            },
        )
        .expect_err("budget fixture must reject in P1");
        if let Some(stage) = fail_stage {
            assert!(matches!(
                error,
                SafeArtifactLoadError::InjectedFailure { stage: actual } if actual == stage
            ));
        }
        (
            witness.snapshot(),
            budget_accounting_observation(accounting.snapshot()),
        )
    }

    fn assert_exact_p1_failure_accounting(
        witness: TextArtifactP1FailureWitness,
        accounting: TextArtifactAccountingObservation,
    ) {
        let map_count = u64::from(witness.text.is_some()) + u64::from(witness.material.is_some());
        let mapped_bytes = witness.text.map_or(0, |map| map.mapped_bytes)
            + witness.material.map_or(0, |map| map.mapped_bytes);
        assert_eq!(accounting.load_attempts, 1);
        assert_eq!(accounting.build_failures, 1);
        assert_eq!(accounting.successful_loads, 0);
        assert_eq!(accounting.drafts_constructed, 0);
        assert_eq!(accounting.object_bytes_received, witness.object_bytes);
        assert_eq!(accounting.object_bytes_retired, witness.object_bytes);
        assert_eq!(accounting.scratch_owners_received, 1);
        assert_eq!(accounting.scratch_owners_retired, 1);
        assert_eq!(accounting.maps_created, map_count);
        assert_eq!(accounting.mapped_bytes_created, mapped_bytes);
        assert_eq!(
            accounting.relocation_writes,
            witness.applied_relocation_count
        );
        assert_eq!(accounting.final_owner_drops, 0);
        assert_eq!(accounting.proven_map_drop_completions, map_count);
        assert_eq!(accounting.proven_mapped_bytes_retired, mapped_bytes);
        assert_eq!(accounting.unconfirmed_map_reclaims, 0);
        assert_eq!(accounting.unconfirmed_mapped_bytes, 0);
        assert_eq!(accounting.contained_dependency_unwinds, 0);
        assert!(!accounting.saturated);
    }

    #[test]
    fn budget_p1_witness_tracks_pre_map_one_map_two_map_and_partial_relocation_failures() {
        let (pre_map, accounting) = injected_budget_p1_failure(mixed_fixture(), None, true);
        assert_eq!(pre_map.text, None);
        assert_eq!(pre_map.material, None);
        assert_eq!(pre_map.applied_relocation_count, 0);
        assert_exact_p1_failure_accounting(pre_map, accounting);

        let (one_map, accounting) =
            injected_budget_p1_failure(mixed_fixture(), Some(LoadStage::TextMapCreated), false);
        assert!(one_map.text.is_some());
        assert_eq!(one_map.material, None);
        assert_eq!(one_map.applied_relocation_count, 0);
        assert_exact_p1_failure_accounting(one_map, accounting);

        let (two_maps, accounting) =
            injected_budget_p1_failure(mixed_fixture(), Some(LoadStage::MaterialMapCreated), false);
        assert!(two_maps.text.is_some());
        assert!(two_maps.material.is_some());
        assert_eq!(two_maps.applied_relocation_count, 0);
        assert_exact_p1_failure_accounting(two_maps, accounting);

        let (partial_relocation, accounting) = injected_budget_p1_failure(
            mixed_fixture(),
            Some(LoadStage::RelocationApplied(0)),
            false,
        );
        assert!(partial_relocation.text.is_some());
        assert!(partial_relocation.material.is_some());
        assert_eq!(partial_relocation.applied_relocation_count, 1);
        assert_exact_p1_failure_accounting(partial_relocation, accounting);
    }

    fn rebind_manifest(bytes: &[u8], manifest: &ArtifactManifest) -> ArtifactManifest {
        ArtifactManifest::try_new(
            manifest.key().clone(),
            ArtifactObjectIdentity::from_bytes(bytes),
            manifest.abi(),
            manifest.definitions().to_vec(),
            manifest.rejected_entries().to_vec(),
            manifest.relocations().to_vec(),
        )
        .expect("test mutation preserves the manifest graph")
    }

    fn replace_relocations(
        bytes: &[u8],
        manifest: &ArtifactManifest,
        relocations: Vec<ArtifactRelocation>,
    ) -> ArtifactManifest {
        ArtifactManifest::try_new(
            manifest.key().clone(),
            ArtifactObjectIdentity::from_bytes(bytes),
            manifest.abi(),
            manifest.definitions().to_vec(),
            manifest.rejected_entries().to_vec(),
            relocations,
        )
        .expect("test relocation inventory remains a valid closed graph")
    }

    #[derive(Debug)]
    struct TestHooks {
        accounting: ArtifactAccountingScope,
        page_size: usize,
        page_requests: AtomicUsize,
        fail_stage: Option<LoadStage>,
        fail_allocation: Option<ArtifactMapKind>,
        fail_seal: Option<ArtifactMapKind>,
        fail_pipeline: bool,
        stages: Mutex<Vec<(LoadStage, LoadObservation)>>,
    }

    impl TestHooks {
        fn recording() -> Self {
            Self {
                accounting: ArtifactAccountingScope::new(),
                page_size: page_size::get(),
                page_requests: AtomicUsize::new(0),
                fail_stage: None,
                fail_allocation: None,
                fail_seal: None,
                fail_pipeline: false,
                stages: Mutex::new(Vec::new()),
            }
        }

        fn with_page_size(page_size: usize) -> Self {
            Self {
                page_size,
                ..Self::recording()
            }
        }

        fn failing_at(stage: LoadStage) -> Self {
            Self {
                fail_stage: Some(stage),
                ..Self::recording()
            }
        }

        fn stages(&self) -> Vec<(LoadStage, LoadObservation)> {
            self.stages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }

        fn page_requests(&self) -> usize {
            self.page_requests.load(Ordering::Relaxed)
        }

        fn accounting_snapshot(&self) -> ArtifactAccountingSnapshot {
            self.accounting.snapshot()
        }
    }

    impl LoaderHooks for TestHooks {
        fn accounting_scope(&self) -> &ArtifactAccountingScope {
            &self.accounting
        }

        fn target_page_size(&self) -> usize {
            self.page_requests.fetch_add(1, Ordering::Relaxed);
            self.page_size
        }

        fn checkpoint(
            &self,
            stage: LoadStage,
            observation: LoadObservation,
        ) -> Result<(), SafeArtifactLoadError> {
            self.stages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((stage, observation));
            if self.fail_stage == Some(stage) {
                return Err(SafeArtifactLoadError::InjectedFailure { stage });
            }
            Ok(())
        }

        fn synchronize_pipeline(&self) -> Result<(), SafeArtifactLoadError> {
            if self.fail_pipeline {
                return Err(SafeArtifactLoadError::PipelineSynchronization {
                    failure: PipelineSynchronizationFailure::Injected,
                });
            }
            synchronize_production_pipeline()
        }

        fn seal_material(
            &self,
            map: TrackedMap<MmapMut>,
        ) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
            if self.fail_seal == Some(ArtifactMapKind::Material) {
                return Err(SafeArtifactLoadError::Protection {
                    map: ArtifactMapKind::Material,
                    source: io::Error::other("injected material protection failure"),
                });
            }
            map.seal_read_only()
        }

        fn seal_text(
            &self,
            map: TrackedMap<MmapMut>,
        ) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
            if self.fail_seal == Some(ArtifactMapKind::Text) {
                return Err(SafeArtifactLoadError::Protection {
                    map: ArtifactMapKind::Text,
                    source: io::Error::other("injected text protection failure"),
                });
            }
            map.seal_read_execute()
        }

        fn create_map(
            &self,
            kind: ArtifactMapKind,
            layout: MapLayout,
        ) -> Result<TrackedMap<MmapMut>, SafeArtifactLoadError> {
            if self.fail_allocation == Some(kind) {
                return Err(SafeArtifactLoadError::MapAllocation {
                    map: kind,
                    source: io::Error::other("injected map allocation failure"),
                });
            }
            create_map(&self.accounting, kind, layout)
        }
    }

    fn counter_delta(
        before: ArtifactAccountingSnapshot,
        after: ArtifactAccountingSnapshot,
    ) -> ArtifactAccountingSnapshot {
        assert!(!before.saturated, "baseline snapshot must remain exact");
        assert!(!after.saturated, "final snapshot must remain exact");
        ArtifactAccountingSnapshot {
            load_attempts: after.load_attempts - before.load_attempts,
            build_failures: after.build_failures - before.build_failures,
            successful_loads: after.successful_loads - before.successful_loads,
            drafts_constructed: after.drafts_constructed - before.drafts_constructed,
            object_bytes_received: after.object_bytes_received - before.object_bytes_received,
            object_bytes_retired: after.object_bytes_retired - before.object_bytes_retired,
            scratch_owners_received: after.scratch_owners_received - before.scratch_owners_received,
            scratch_owners_retired: after.scratch_owners_retired - before.scratch_owners_retired,
            maps_created: after.maps_created - before.maps_created,
            mapped_bytes_created: after.mapped_bytes_created - before.mapped_bytes_created,
            relocation_writes: after.relocation_writes - before.relocation_writes,
            final_owner_drops: after.final_owner_drops - before.final_owner_drops,
            proven_map_drop_completions: after.proven_map_drop_completions
                - before.proven_map_drop_completions,
            proven_mapped_bytes_retired: after.proven_mapped_bytes_retired
                - before.proven_mapped_bytes_retired,
            unconfirmed_map_reclaims: after.unconfirmed_map_reclaims
                - before.unconfirmed_map_reclaims,
            unconfirmed_mapped_bytes: after.unconfirmed_mapped_bytes
                - before.unconfirmed_mapped_bytes,
            contained_dependency_unwinds: after.contained_dependency_unwinds
                - before.contained_dependency_unwinds,
            saturated: false,
        }
    }

    fn assert_map_terminal_conservation(
        delta: ArtifactAccountingSnapshot,
        live_maps: u64,
        live_mapped_bytes: u64,
    ) {
        assert!(
            delta.map_terminals_conserve(live_maps, live_mapped_bytes),
            "every created map and mapped byte has one terminal or one live owner: {delta:?}"
        );
    }

    fn assert_load_terminal_conservation(delta: ArtifactAccountingSnapshot) {
        assert!(
            delta.load_terminals_conserve(),
            "every load attempt has one failure or successful-return terminal: {delta:?}"
        );
    }

    fn assert_final_owner_terminal_conservation(
        delta: ArtifactAccountingSnapshot,
        live_owners: u64,
    ) {
        assert!(
            delta.final_owner_terminals_conserve(live_owners),
            "every constructed draft transfers to one final-owner drop or one live owner: {delta:?}"
        );
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn host_and_pipeline_cfg_branches_are_inverse() {
        #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
        {
            ensure_supported_host().expect("x86_64 Linux host is admitted outside Miri");
            synchronize_production_pipeline().expect("production pipeline synchronizes");
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "linux", not(miri))))]
        {
            assert!(matches!(
                ensure_supported_host(),
                Err(SafeArtifactLoadError::UnsupportedHost { .. })
            ));
            assert!(matches!(
                synchronize_production_pipeline(),
                Err(SafeArtifactLoadError::UnsupportedHost { .. })
            ));
        }
    }

    #[test]
    fn mixed_fixture_seals_one_exact_closed_artifact() {
        let artifact = mixed_fixture();
        assert_eq!(artifact.object().len(), 6_440);
        let hooks = TestHooks::recording();
        let before = hooks.accounting_snapshot();
        let (object, manifest) = artifact.into_parts();
        let draft = load_parts_with_hooks(object, manifest, &hooks).expect("safe fixture load");

        assert_eq!(draft.facts.temporary_object_bytes, 6_440);
        assert_eq!(draft.facts.layout_scratch_peak_bytes, 3_064);
        assert_eq!(draft.facts.target_page_size, 4_096);
        assert_eq!(
            draft.facts.text,
            MapLayout {
                content_bytes: 3_294,
                logical_bytes: 3_296,
                mapped_bytes: 4_096,
                internal_padding_bytes: 2,
                tail_padding_bytes: 800,
                section_count: 5,
            }
        );
        assert_eq!(
            draft.facts.material,
            MapLayout {
                content_bytes: 254,
                logical_bytes: 254,
                mapped_bytes: 4_096,
                internal_padding_bytes: 0,
                tail_padding_bytes: 3_842,
                section_count: 1,
            }
        );
        assert_eq!(draft.facts.map_count, 2);
        assert_eq!(draft.facts.definition_count, 5);
        assert_eq!(draft.facts.material_count, 8);
        assert_eq!(draft.facts.relocation_count, 3);
        assert_eq!(draft.facts.relocation_field_bytes, 12);
        assert_eq!(
            draft
                .facts
                .definitions
                .iter()
                .map(|definition| definition.identity)
                .collect::<Vec<_>>(),
            draft
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            draft
                .facts
                .relocations
                .iter()
                .map(|relocation| relocation.relocation)
                .collect::<Vec<_>>(),
            draft.manifest.relocations()
        );
        assert_eq!(
            draft
                .facts
                .materials
                .iter()
                .map(|material| (material.definition, material.ordinal, material.kind))
                .collect::<Vec<_>>(),
            draft
                .manifest
                .definitions()
                .iter()
                .flat_map(|definition| {
                    definition
                        .materials()
                        .iter()
                        .enumerate()
                        .map(|(ordinal, material)| {
                            (
                                definition.identity(),
                                u32::try_from(ordinal).expect("fixture material ordinal fits"),
                                material.kind(),
                            )
                        })
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(draft.facts.text_protection, FinalMapProtection::ReadExecute);
        assert_eq!(
            draft.facts.material_protection,
            Some(FinalMapProtection::ReadOnly)
        );
        assert_eq!(draft.facts.cache, TargetCacheDisposition::CoherentX86_64);
        assert_eq!(
            draft.facts.pipeline,
            PipelineDisposition::ProcessWideSynchronized
        );
        assert_eq!(
            draft.facts.platform_unwind,
            PlatformUnwindDisposition::NotRegisteredForProduct
        );
        assert_eq!(draft.facts.unavailable_costs, UNAVAILABLE_LOAD_COSTS);
        assert_eq!(draft.text.bytes().len(), 3_296);
        assert_eq!(
            draft.material.as_ref().map(|map| map.bytes().len()),
            Some(254)
        );
        assert_eq!(draft.facts.sections.len(), 6);
        assert_eq!(
            draft
                .facts
                .sections
                .iter()
                .map(|section| section.requested)
                .collect::<Vec<_>>(),
            vec![1, 1, 1, 1, 1, 8]
        );
        assert!(draft.facts.sections.iter().all(|section| {
            section.requested == section.verified
                && match section.map {
                    ArtifactMapKind::Text => {
                        (draft.text.base() + section.map_offset) % section.verified == 0
                    }
                    ArtifactMapKind::Material => {
                        (draft.material.as_ref().expect("material map").base() + section.map_offset)
                            % section.verified
                            == 0
                    }
                }
        }));
        assert_eq!(draft.text.base() % 4_096, 0);
        assert_eq!(
            draft.material.as_ref().expect("material map").base() % 4_096,
            0
        );

        for relocation in &draft.facts.relocations {
            let source = draft
                .facts
                .definitions
                .iter()
                .find(|definition| definition.identity == relocation.relocation.source())
                .expect("relocation source placement");
            let target = draft
                .facts
                .definitions
                .iter()
                .find(|definition| definition.identity == relocation.relocation.target())
                .expect("relocation target placement");
            let source_offset = usize::try_from(relocation.relocation.offset())
                .expect("fixture relocation offset fits");
            assert_eq!(relocation.text_offset, source.text_offset + source_offset);
            let expected = i32::try_from(
                i128::try_from(target.text_offset).expect("target offset fits")
                    - i128::try_from(relocation.text_offset).expect("source offset fits")
                    + i128::from(relocation.relocation.addend()),
            )
            .expect("fixture displacement fits")
            .to_le_bytes();
            assert_eq!(
                &draft.text.bytes()
                    [relocation.text_offset..relocation.text_offset + RELOCATION_FIELD_BYTES],
                &expected
            );
        }

        let expected_stages = [
            vec![
                LoadStage::TextMapCreated,
                LoadStage::MaterialMapCreated,
                LoadStage::ActualAlignmentsValidated,
            ],
            (0..6).map(LoadStage::SectionCopied).collect(),
            (0..3).map(LoadStage::RelocationApplied).collect(),
            vec![
                LoadStage::BeforeMaterialSeal,
                LoadStage::MaterialSealed,
                LoadStage::BeforeTextSeal,
                LoadStage::TextSealed,
                LoadStage::CacheDispositionRecorded,
                LoadStage::PipelineSynchronized,
                LoadStage::ScratchRetired,
                LoadStage::DraftConstructed,
            ],
        ]
        .concat();
        let stages = hooks.stages();
        assert_eq!(
            stages.iter().map(|(stage, _)| *stage).collect::<Vec<_>>(),
            expected_stages
        );
        let first_copy = stages
            .iter()
            .position(|(stage, _)| matches!(stage, LoadStage::SectionCopied(_)))
            .expect("copy stage");
        assert_eq!(
            stages[first_copy - 1].0,
            LoadStage::ActualAlignmentsValidated
        );
        assert!(stages[..=first_copy].iter().all(|(_, observation)| {
            observation
                .text
                .is_none_or(|map| map.protection == ObservedProtection::Writable)
                && observation
                    .material
                    .is_none_or(|map| map.protection == ObservedProtection::Writable)
        }));

        let loaded = hooks.accounting_snapshot();
        let loaded_delta = counter_delta(before, loaded);
        assert_load_terminal_conservation(loaded_delta);
        assert_final_owner_terminal_conservation(loaded_delta, 1);
        assert_map_terminal_conservation(loaded_delta, 2, 8_192);
        assert_eq!(
            loaded_delta,
            ArtifactAccountingSnapshot {
                load_attempts: 1,
                build_failures: 0,
                successful_loads: 1,
                drafts_constructed: 1,
                object_bytes_received: 6_440,
                object_bytes_retired: 6_440,
                scratch_owners_received: 1,
                scratch_owners_retired: 1,
                maps_created: 2,
                mapped_bytes_created: 8_192,
                relocation_writes: 3,
                final_owner_drops: 0,
                proven_map_drop_completions: 0,
                proven_mapped_bytes_retired: 0,
                unconfirmed_map_reclaims: 0,
                unconfirmed_mapped_bytes: 0,
                contained_dependency_unwinds: 0,
                saturated: false,
            }
        );
        let expected_manifest = draft.manifest.canonical_bytes();
        let expected_key = draft.manifest.key().canonical_bytes();
        let expected_object = draft.manifest.object();
        let expected_abi = draft.manifest.abi();
        let artifact = seal_artifact_draft(draft).expect("closed fixture seal");
        assert_eq!(artifact.descriptor.canonical_manifest(), expected_manifest);
        assert_eq!(artifact.descriptor.canonical_key(), expected_key);
        assert_eq!(artifact.descriptor.object(), expected_object);
        assert_eq!(artifact.descriptor.abi(), expected_abi);
        assert_eq!(
            artifact.descriptor.product(),
            NativeExecutionProduct::LegacyOwningAbi12
        );
        let ledger = artifact.descriptor.ledger();
        assert_eq!(ledger.target_page_size(), 4_096);
        assert_eq!(ledger.text().content_bytes(), 3_294);
        assert_eq!(ledger.text().logical_bytes(), 3_296);
        assert_eq!(ledger.text().mapped_bytes(), 4_096);
        assert_eq!(ledger.text().internal_padding_bytes(), 2);
        assert_eq!(ledger.text().tail_padding_bytes(), 800);
        assert_eq!(ledger.text().section_count(), 5);
        let material_ledger = ledger.material().expect("mixed material ledger");
        assert_eq!(material_ledger.content_bytes(), 254);
        assert_eq!(material_ledger.logical_bytes(), 254);
        assert_eq!(material_ledger.mapped_bytes(), 4_096);
        assert_eq!(material_ledger.internal_padding_bytes(), 0);
        assert_eq!(material_ledger.tail_padding_bytes(), 3_842);
        assert_eq!(material_ledger.section_count(), 1);
        assert_eq!(ledger.logical_bytes(), 3_550);
        assert_eq!(ledger.mapped_bytes(), 8_192);
        assert_eq!(ledger.padding_bytes(), 4_644);
        assert_eq!(
            ledger.canonical_descriptor_bytes(),
            u64::try_from(expected_manifest.len()).expect("manifest length fits")
        );
        assert_eq!(
            ledger.canonical_key_bytes(),
            u64::try_from(expected_key.len()).expect("key length fits")
        );
        assert_eq!(
            ledger.section_inventory_bytes(),
            u64::try_from(std::mem::size_of_val(artifact.descriptor.sections()))
                .expect("section inventory fits")
        );
        assert_eq!(
            ledger.definition_inventory_bytes(),
            u64::try_from(std::mem::size_of_val(artifact.descriptor.definitions()))
                .expect("definition inventory fits")
        );
        assert_eq!(
            ledger.material_inventory_bytes(),
            u64::try_from(std::mem::size_of_val(artifact.descriptor.materials()))
                .expect("material inventory fits")
        );
        assert_eq!(
            ledger.relocation_inventory_bytes(),
            u64::try_from(std::mem::size_of_val(artifact.descriptor.relocations()))
                .expect("relocation inventory fits")
        );
        assert_eq!(
            ledger.schema_owner_bytes(),
            u64::try_from(size_of::<TextArtifactDescriptor>()).expect("descriptor size fits")
        );
        assert_eq!(
            ledger.concrete_owner_bytes(),
            u64::try_from(size_of::<TextArtifact>() - size_of::<TextArtifactDescriptor>())
                .expect("concrete owner size fits")
        );
        let inventory_bytes = ledger.section_inventory_bytes()
            + ledger.definition_inventory_bytes()
            + ledger.material_inventory_bytes()
            + ledger.relocation_inventory_bytes();
        assert_eq!(
            ledger.retained_schema_bytes(),
            ledger.schema_owner_bytes() + inventory_bytes
        );
        assert_eq!(
            ledger.retained_heap_bytes(),
            ledger.canonical_descriptor_bytes()
                + ledger.canonical_key_bytes()
                + ledger.retained_schema_bytes()
                + ledger.concrete_owner_bytes()
        );
        assert_eq!(
            ledger.retained_requested_bytes(),
            ledger.mapped_bytes() + ledger.retained_heap_bytes()
        );
        assert_eq!(
            ledger.source_map(),
            TextArtifactSourceMapDisposition::AbsentForProduct
        );
        assert_eq!(ledger.source_map_bytes(), 0);
        assert_eq!(ledger.material_bytes(), 254);
        assert_eq!(ledger.relocation_bytes(), 12);
        assert_eq!(ledger.temporary_object_bytes(), 6_440);
        assert_eq!(ledger.build_scratch_peak_bytes(), 3_064);
        assert!(ledger.seal_scratch_peak_bytes() > 0);
        assert_eq!(
            ledger.transient_peak_bytes(),
            (ledger.temporary_object_bytes() + ledger.build_scratch_peak_bytes())
                .max(ledger.seal_scratch_peak_bytes())
        );
        assert_eq!(ledger.cache(), TargetCacheDisposition::CoherentX86_64);
        assert_eq!(
            ledger.pipeline(),
            PipelineDisposition::ProcessWideSynchronized
        );
        assert_eq!(
            ledger.platform_unwind(),
            PlatformUnwindDisposition::NotRegisteredForProduct
        );
        assert_eq!(ledger.platform_unwind_bytes(), 0);
        assert_eq!(ledger.unavailable_costs(), &UNAVAILABLE_LOAD_COSTS);
        assert_eq!(artifact.descriptor.sections().len(), 6);
        assert!(
            artifact
                .descriptor
                .sections()
                .iter()
                .enumerate()
                .all(|(ordinal, section)| {
                    section.ordinal().get()
                        == u32::try_from(ordinal).expect("fixture section ordinal fits")
                        && section.source_section() != 0
                        && section.requested_alignment() == section.verified_alignment()
                })
        );
        assert_eq!(artifact.descriptor.definitions().len(), 5);
        assert!(artifact.descriptor.definitions().iter().enumerate().all(
            |(ordinal, definition)| {
                definition.ordinal().get()
                    == u32::try_from(ordinal).expect("fixture definition ordinal fits")
                    && definition.code_size() != 0
                    && definition.source_section() != 0
                    && definition.text_offset() >= definition.section_relative_offset()
            }
        ));
        assert_eq!(artifact.descriptor.materials().len(), 8);
        assert!(artifact.descriptor.materials().iter().all(|material| {
            material.source_section() != 0
                && material.byte_len() != 0
                && material.material_offset() >= material.section_relative_offset()
        }));
        assert_eq!(artifact.descriptor.relocations().len(), 3);
        for relocation in artifact.descriptor.relocations() {
            let source = artifact.descriptor.definitions()[usize::try_from(
                relocation.source_definition().get(),
            )
            .expect("source ordinal fits")];
            let target = artifact.descriptor.definitions()[usize::try_from(
                relocation.target_definition().get(),
            )
            .expect("target ordinal fits")];
            assert_eq!(source.identity(), relocation.relocation().source());
            assert_eq!(target.identity(), relocation.relocation().target());
            assert_eq!(source.source_section(), relocation.source_section());
            assert_eq!(
                source.section_relative_offset() + relocation.relocation().offset(),
                relocation.section_relative_offset()
            );
            let offset = usize::try_from(relocation.text_offset()).expect("text offset fits");
            assert_eq!(
                &artifact.text.bytes()[offset..offset + RELOCATION_FIELD_BYTES],
                &relocation.patched_bytes()
            );
        }
        assert_eq!(Arc::strong_count(&artifact), 1);
        drop(artifact);
        let retired = hooks.accounting_snapshot();
        let retired_delta = counter_delta(before, retired);
        assert_load_terminal_conservation(retired_delta);
        assert_final_owner_terminal_conservation(retired_delta, 0);
        assert_map_terminal_conservation(retired_delta, 0, 0);
        assert_eq!(
            counter_delta(loaded, retired),
            ArtifactAccountingSnapshot {
                scratch_owners_received: 1,
                scratch_owners_retired: 1,
                final_owner_drops: 1,
                proven_map_drop_completions: 2,
                proven_mapped_bytes_retired: 8_192,
                ..ArtifactAccountingSnapshot::default()
            }
        );
    }

    #[test]
    fn material_free_fixture_owns_only_one_rx_map() {
        let accounting = ArtifactAccountingScope::new();
        let artifact = load_static_module_artifact(material_free_fixture(), &accounting)
            .expect("material-free fixture loads");
        assert_eq!(artifact.descriptor.ledger().material(), None);
        assert_eq!(artifact.descriptor.ledger().material_bytes(), 0);
        assert!(artifact.descriptor.materials().is_empty());
        assert!(artifact.material.is_none());
        assert_eq!(
            artifact.descriptor.ledger().text().protection(),
            FinalMapProtection::ReadExecute
        );
    }

    #[test]
    fn equal_artifacts_keep_owner_local_accounting_out_of_vm_neutral_content() {
        assert_send_sync::<ArtifactAccountingScope>();
        assert_send_sync::<TrackedMap<Mmap>>();
        assert_send_sync::<UnpublishedArtifactDraft>();
        assert_send_sync::<TextArtifact>();
        assert!(std::mem::needs_drop::<UnpublishedArtifactDraft>());
        assert!(std::mem::needs_drop::<TextArtifact>());
        assert_eq!(
            size_of::<Option<TrackedMap<Mmap>>>(),
            size_of::<TrackedMap<Mmap>>()
        );

        let first_accounting = ArtifactAccountingScope::new();
        let second_accounting = ArtifactAccountingScope::new();
        let first = load_static_module_artifact(mixed_fixture(), &first_accounting)
            .expect("first exact load");
        let second = load_static_module_artifact(mixed_fixture(), &second_accounting)
            .expect("second exact load");
        assert_eq!(first.descriptor, second.descriptor);
        assert_ne!(first.text.base(), second.text.base());
        assert_eq!(first_accounting.snapshot(), second_accounting.snapshot());
        let debug = format!("{first:?}");
        assert!(!debug.contains("ArtifactAccounting"));
        assert!(!debug.contains(&first.text.base().to_string()));
        assert!(!debug.contains(&format!("0x{:x}", first.text.base())));

        let second_loaded = second_accounting.snapshot();
        let retained = Arc::clone(&first);
        assert_eq!(Arc::strong_count(&first), 2);
        drop(first);
        assert_eq!(Arc::strong_count(&retained), 1);
        drop(retained);
        let first_retired = first_accounting.snapshot();
        assert_load_terminal_conservation(first_retired);
        assert_final_owner_terminal_conservation(first_retired, 0);
        assert_map_terminal_conservation(first_retired, 0, 0);
        assert_eq!(first_retired.final_owner_drops, 1);
        assert_eq!(first_retired.proven_map_drop_completions, 2);
        assert_eq!(second_accounting.snapshot(), second_loaded);
        drop(second);
        let second_retired = second_accounting.snapshot();
        assert_load_terminal_conservation(second_retired);
        assert_final_owner_terminal_conservation(second_retired, 0);
        assert_map_terminal_conservation(second_retired, 0, 0);
        assert_eq!(second_retired.final_owner_drops, 1);
        assert_eq!(second_retired.proven_map_drop_completions, 2);
    }

    #[derive(Default)]
    struct LedgerOverrides {
        target_page_size: Option<u64>,
        text: Option<TextArtifactMapLedger>,
        logical_bytes: Option<u64>,
        mapped_bytes: Option<u64>,
        padding_bytes: Option<u64>,
        canonical_descriptor_bytes: Option<u64>,
        canonical_key_bytes: Option<u64>,
        retained_schema_bytes: Option<u64>,
        retained_heap_bytes: Option<u64>,
        retained_requested_bytes: Option<u64>,
        source_map_bytes: Option<u64>,
        material_bytes: Option<u64>,
        relocation_bytes: Option<u64>,
        temporary_object_bytes: Option<u64>,
        build_scratch_peak_bytes: Option<u64>,
        seal_scratch_peak_bytes: Option<u64>,
        transient_peak_bytes: Option<u64>,
        platform_unwind_bytes: Option<u64>,
        unavailable_costs: Option<[UnavailableLoadCost; UNAVAILABLE_LOAD_COSTS.len()]>,
    }

    fn replace_ledger(parts: &mut TextArtifactDescriptorParts, overrides: LedgerOverrides) {
        let ledger = &parts.ledger;
        parts.ledger = TextArtifactLedger::new(
            overrides
                .target_page_size
                .unwrap_or(ledger.target_page_size()),
            overrides.text.unwrap_or(ledger.text()),
            ledger.material(),
            overrides.logical_bytes.unwrap_or(ledger.logical_bytes()),
            overrides.mapped_bytes.unwrap_or(ledger.mapped_bytes()),
            overrides.padding_bytes.unwrap_or(ledger.padding_bytes()),
            overrides
                .canonical_descriptor_bytes
                .unwrap_or(ledger.canonical_descriptor_bytes()),
            overrides
                .canonical_key_bytes
                .unwrap_or(ledger.canonical_key_bytes()),
            ledger.section_inventory_bytes(),
            ledger.definition_inventory_bytes(),
            ledger.material_inventory_bytes(),
            ledger.relocation_inventory_bytes(),
            ledger.schema_owner_bytes(),
            ledger.concrete_owner_bytes(),
            overrides
                .retained_schema_bytes
                .unwrap_or(ledger.retained_schema_bytes()),
            overrides
                .retained_heap_bytes
                .unwrap_or(ledger.retained_heap_bytes()),
            overrides
                .retained_requested_bytes
                .unwrap_or(ledger.retained_requested_bytes()),
            ledger.source_map(),
            overrides
                .source_map_bytes
                .unwrap_or(ledger.source_map_bytes()),
            overrides.material_bytes.unwrap_or(ledger.material_bytes()),
            overrides
                .relocation_bytes
                .unwrap_or(ledger.relocation_bytes()),
            overrides
                .temporary_object_bytes
                .unwrap_or(ledger.temporary_object_bytes()),
            overrides
                .build_scratch_peak_bytes
                .unwrap_or(ledger.build_scratch_peak_bytes()),
            overrides
                .seal_scratch_peak_bytes
                .unwrap_or(ledger.seal_scratch_peak_bytes()),
            overrides
                .transient_peak_bytes
                .unwrap_or(ledger.transient_peak_bytes()),
            ledger.cache(),
            ledger.pipeline(),
            ledger.platform_unwind(),
            overrides
                .platform_unwind_bytes
                .unwrap_or(ledger.platform_unwind_bytes()),
            overrides
                .unavailable_costs
                .unwrap_or(*ledger.unavailable_costs()),
        );
    }

    fn map_with_extents(
        map: TextArtifactMapLedger,
        content_bytes: u64,
        logical_bytes: u64,
        mapped_bytes: u64,
        internal_padding_bytes: u64,
        tail_padding_bytes: u64,
    ) -> TextArtifactMapLedger {
        TextArtifactMapLedger::new(
            map.kind(),
            content_bytes,
            logical_bytes,
            mapped_bytes,
            internal_padding_bytes,
            tail_padding_bytes,
            map.section_count(),
            map.protection(),
        )
    }

    fn seal_mutation_error(
        mutate: impl FnOnce(&mut TextArtifactDescriptorParts),
    ) -> SafeArtifactLoadError {
        seal_join_mutation_error(mutate, |_, _| {})
    }

    fn seal_join_mutation_error(
        mutate: impl FnOnce(&mut TextArtifactDescriptorParts),
        mutate_join: impl FnOnce(&mut TrackedMap<Mmap>, Option<&mut TrackedMap<Mmap>>),
    ) -> SafeArtifactLoadError {
        let hooks = TestHooks::recording();
        let before = hooks.accounting_snapshot();
        let (object, manifest) = mixed_fixture().into_parts();
        let draft = load_parts_with_hooks(object, manifest, &hooks)
            .expect("mutation fixture reaches one complete draft");
        let error = seal_artifact_draft_with_join_mutation(draft, mutate, mutate_join)
            .expect_err("mutated seal must reject without a partial artifact");
        let delta = counter_delta(before, hooks.accounting_snapshot());
        assert_load_terminal_conservation(delta);
        assert_final_owner_terminal_conservation(delta, 0);
        assert_map_terminal_conservation(delta, 0, 0);
        assert_eq!(delta.drafts_constructed, 1);
        assert_eq!(delta.final_owner_drops, 1);
        assert_eq!(delta.proven_map_drop_completions, 2);
        assert_eq!(delta.proven_mapped_bytes_retired, 8_192);
        error
    }

    fn assert_seal_schema_error(error: SafeArtifactLoadError) {
        assert!(
            matches!(error, SafeArtifactLoadError::Descriptor(_)),
            "inventory mutation must fail in the closed value schema: {error:?}"
        );
    }

    #[test]
    fn seal_rejects_removed_duplicated_and_reordered_inventories() {
        let mutations: [fn(&mut TextArtifactDescriptorParts); 12] = [
            |parts| {
                parts.sections.pop();
            },
            |parts| parts.sections[1] = parts.sections[0],
            |parts| parts.sections.swap(0, 1),
            |parts| {
                parts.definitions.pop();
            },
            |parts| parts.definitions[1] = parts.definitions[0],
            |parts| parts.definitions.swap(0, 1),
            |parts| {
                parts.materials.pop();
            },
            |parts| parts.materials[1] = parts.materials[0],
            |parts| parts.materials.swap(0, 1),
            |parts| {
                parts.relocations.pop();
            },
            |parts| parts.relocations[1] = parts.relocations[0],
            |parts| parts.relocations.swap(0, 1),
        ];
        for mutate in mutations {
            assert_seal_schema_error(seal_mutation_error(mutate));
        }
    }

    #[test]
    fn descriptor_and_physical_join_reject_coordinated_layout_mutations() {
        let extra_page = seal_mutation_error(|parts| {
            let page = parts.ledger.target_page_size();
            let text = parts.ledger.text();
            replace_ledger(
                parts,
                LedgerOverrides {
                    text: Some(map_with_extents(
                        text,
                        text.content_bytes(),
                        text.logical_bytes(),
                        text.mapped_bytes() + page,
                        text.internal_padding_bytes(),
                        text.tail_padding_bytes() + page,
                    )),
                    mapped_bytes: Some(parts.ledger.mapped_bytes() + page),
                    padding_bytes: Some(parts.ledger.padding_bytes() + page),
                    retained_requested_bytes: Some(parts.ledger.retained_requested_bytes() + page),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            extra_page,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::MapEquation(
                ArtifactMapKind::Text
            ))
        ));

        let extra_interior_gap = seal_mutation_error(|parts| {
            let page = parts.ledger.target_page_size();
            let first_shifted_offset = parts
                .sections
                .iter()
                .find(|section| section.map() == ArtifactMapKind::Text && section.map_offset() != 0)
                .expect("fixture has a later text section")
                .map_offset();
            for section in &mut parts.sections {
                if section.map() == ArtifactMapKind::Text
                    && section.map_offset() >= first_shifted_offset
                {
                    *section = TextArtifactSection::new(
                        section.ordinal(),
                        section.source_section(),
                        section.map(),
                        section.map_offset() + page,
                        section.content_bytes(),
                        section.requested_alignment(),
                        section.verified_alignment(),
                    );
                }
            }
            let text = parts.ledger.text();
            replace_ledger(
                parts,
                LedgerOverrides {
                    text: Some(map_with_extents(
                        text,
                        text.content_bytes(),
                        text.logical_bytes() + page,
                        text.mapped_bytes() + page,
                        text.internal_padding_bytes() + page,
                        text.tail_padding_bytes(),
                    )),
                    logical_bytes: Some(parts.ledger.logical_bytes() + page),
                    mapped_bytes: Some(parts.ledger.mapped_bytes() + page),
                    padding_bytes: Some(parts.ledger.padding_bytes() + page),
                    retained_requested_bytes: Some(parts.ledger.retained_requested_bytes() + page),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            extra_interior_gap,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::SectionPlacement { .. })
        ));

        let shifted_source_coordinates = seal_mutation_error(|parts| {
            const SHIFT: u32 = 100;
            for section in &mut parts.sections {
                *section = TextArtifactSection::new(
                    section.ordinal(),
                    section.source_section() + SHIFT,
                    section.map(),
                    section.map_offset(),
                    section.content_bytes(),
                    section.requested_alignment(),
                    section.verified_alignment(),
                );
            }
            for definition in &mut parts.definitions {
                *definition = TextArtifactDefinition::new(
                    definition.ordinal(),
                    definition.identity(),
                    definition.entry_ordinal(),
                    definition.source_section() + SHIFT,
                    definition.section_relative_offset(),
                    definition.text_offset(),
                    definition.code_size(),
                );
            }
            for material in &mut parts.materials {
                *material = TextArtifactMaterial::new(
                    material.definition(),
                    material.ordinal(),
                    material.kind(),
                    material.source_section() + SHIFT,
                    material.section_relative_offset(),
                    material.material_offset(),
                    material.byte_len(),
                );
            }
            for relocation in &mut parts.relocations {
                *relocation = TextArtifactRelocation::new(
                    relocation.ordinal(),
                    relocation.relocation(),
                    relocation.source_definition(),
                    relocation.target_definition(),
                    relocation.source_section() + SHIFT,
                    relocation.section_relative_offset(),
                    relocation.text_offset(),
                    relocation.patched_bytes(),
                );
            }
        });
        assert!(matches!(
            shifted_source_coordinates,
            SafeArtifactLoadError::PhysicalJoin {
                fact: "section coordinates"
            }
        ));

        let physical_map_mismatch =
            seal_join_mutation_error(|_| {}, |text, _| text.mapped_bytes += 4_096);
        assert!(matches!(
            physical_map_mismatch,
            SafeArtifactLoadError::PhysicalJoin {
                fact: "text layout or physical map"
            }
        ));

        let coordinated_build_peak = seal_mutation_error(|parts| {
            let build_scratch = parts.ledger.build_scratch_peak_bytes() + 1;
            let transient = (parts.ledger.temporary_object_bytes() + build_scratch)
                .max(parts.ledger.seal_scratch_peak_bytes());
            replace_ledger(
                parts,
                LedgerOverrides {
                    build_scratch_peak_bytes: Some(build_scratch),
                    transient_peak_bytes: Some(transient),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            coordinated_build_peak,
            SafeArtifactLoadError::PhysicalJoin {
                fact: "immutable ledger facts"
            }
        ));

        let coordinated_seal_peak = seal_mutation_error(|parts| {
            let seal_scratch = parts.ledger.seal_scratch_peak_bytes() + 1;
            let build_peak =
                parts.ledger.temporary_object_bytes() + parts.ledger.build_scratch_peak_bytes();
            replace_ledger(
                parts,
                LedgerOverrides {
                    seal_scratch_peak_bytes: Some(seal_scratch),
                    transient_peak_bytes: Some(build_peak.max(seal_scratch)),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            coordinated_seal_peak,
            SafeArtifactLoadError::PhysicalJoin {
                fact: "immutable ledger facts"
            }
        ));
    }

    #[test]
    fn seal_rejects_ledger_overflow_misattribution_and_open_relocations() {
        let descriptor_error = seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    canonical_descriptor_bytes: Some(parts.ledger.canonical_descriptor_bytes() + 1),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            descriptor_error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::DescriptorBytes)
        ));
        let source_map_error = seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    source_map_bytes: Some(1),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            source_map_error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::SourceMapDisposition)
        ));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    platform_unwind_bytes: Some(1),
                    ..LedgerOverrides::default()
                },
            );
        }));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    temporary_object_bytes: Some(parts.ledger.temporary_object_bytes() + 1),
                    ..LedgerOverrides::default()
                },
            );
        }));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    material_bytes: Some(parts.ledger.material_bytes() + 1),
                    ..LedgerOverrides::default()
                },
            );
        }));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    relocation_bytes: Some(parts.ledger.relocation_bytes() + 1),
                    ..LedgerOverrides::default()
                },
            );
        }));
        let aggregate_error = seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    logical_bytes: Some(parts.ledger.logical_bytes() + 1),
                    mapped_bytes: Some(parts.ledger.mapped_bytes() + 1),
                    padding_bytes: Some(parts.ledger.padding_bytes() + 1),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            aggregate_error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::AggregateMapBytes)
        ));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            replace_ledger(
                parts,
                LedgerOverrides {
                    transient_peak_bytes: Some(parts.ledger.transient_peak_bytes() + 1),
                    ..LedgerOverrides::default()
                },
            );
        }));
        let overflow_error = seal_mutation_error(|parts| {
            let text = parts.ledger.text();
            replace_ledger(
                parts,
                LedgerOverrides {
                    text: Some(map_with_extents(
                        text,
                        u64::MAX,
                        text.logical_bytes(),
                        text.mapped_bytes(),
                        1,
                        text.tail_padding_bytes(),
                    )),
                    ..LedgerOverrides::default()
                },
            );
        });
        assert!(matches!(
            overflow_error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::Overflow(
                "map logical bytes"
            ))
        ));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            let section = parts.sections[0];
            parts.sections[0] = TextArtifactSection::new(
                section.ordinal(),
                section.source_section(),
                section.map(),
                section.map_offset(),
                section.content_bytes(),
                section.requested_alignment(),
                section.verified_alignment() * 2,
            );
        }));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            let definition = parts.definitions[0];
            parts.definitions[0] = TextArtifactDefinition::new(
                definition.ordinal(),
                definition.identity(),
                definition.entry_ordinal(),
                u32::MAX,
                definition.section_relative_offset(),
                definition.text_offset(),
                definition.code_size(),
            );
        }));
        assert_seal_schema_error(seal_mutation_error(|parts| {
            let material = parts.materials[0];
            parts.materials[0] = TextArtifactMaterial::new(
                material.definition(),
                material.ordinal(),
                material.kind(),
                material.source_section(),
                u64::MAX,
                material.material_offset(),
                material.byte_len(),
            );
        }));
        let closure_error = seal_mutation_error(|parts| {
            let relocation = parts.relocations[0];
            parts.relocations[0] = TextArtifactRelocation::new(
                relocation.ordinal(),
                relocation.relocation(),
                relocation.source_definition(),
                TextArtifactDefinitionOrdinal::new(u32::MAX),
                relocation.source_section(),
                relocation.section_relative_offset(),
                relocation.text_offset(),
                relocation.patched_bytes(),
            );
        });
        assert!(matches!(
            closure_error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::RelocationClosure {
                relocation
            }) if relocation.get() == 0
        ));
        let crossing_error = seal_mutation_error(|parts| {
            let relocation = parts.relocations[0];
            parts.relocations[0] = TextArtifactRelocation::new(
                relocation.ordinal(),
                relocation.relocation(),
                relocation.source_definition(),
                relocation.target_definition(),
                relocation.source_section(),
                u64::MAX,
                relocation.text_offset(),
                relocation.patched_bytes(),
            );
        });
        assert!(matches!(
            crossing_error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::Overflow(
                "relocation section extent"
            ))
        ));

        let error = seal_mutation_error(|parts| {
            let relocation = parts.relocations[0];
            let mut patched = relocation.patched_bytes();
            patched[0] ^= 0xff;
            parts.relocations[0] = TextArtifactRelocation::new(
                relocation.ordinal(),
                relocation.relocation(),
                relocation.source_definition(),
                relocation.target_definition(),
                relocation.source_section(),
                relocation.section_relative_offset(),
                relocation.text_offset(),
                patched,
            );
        });
        assert!(matches!(
            error,
            SafeArtifactLoadError::Descriptor(TextArtifactDescriptorError::RelocationBytes {
                relocation
            }) if relocation.get() == 0
        ));

        assert_seal_schema_error(seal_mutation_error(|parts| {
            let mut unavailable = *parts.ledger.unavailable_costs();
            unavailable[1] = unavailable[0];
            replace_ledger(
                parts,
                LedgerOverrides {
                    unavailable_costs: Some(unavailable),
                    ..LedgerOverrides::default()
                },
            );
        }));
    }

    #[test]
    fn relocation_shape_and_target_subset_fail_closed_independently() {
        for (kind, encoding, width, addend, implicit) in [
            (
                RelocationKind::Absolute,
                RelocationEncoding::X86Branch,
                32,
                -4,
                false,
            ),
            (
                RelocationKind::GotRelative,
                RelocationEncoding::X86Branch,
                32,
                -4,
                false,
            ),
            (
                RelocationKind::PltRelative,
                RelocationEncoding::Generic,
                32,
                -4,
                false,
            ),
            (
                RelocationKind::PltRelative,
                RelocationEncoding::Unknown,
                32,
                -4,
                false,
            ),
            (
                RelocationKind::PltRelative,
                RelocationEncoding::X86Branch,
                64,
                -4,
                false,
            ),
            (
                RelocationKind::PltRelative,
                RelocationEncoding::X86Branch,
                32,
                0,
                false,
            ),
            (
                RelocationKind::PltRelative,
                RelocationEncoding::X86Branch,
                32,
                -4,
                true,
            ),
        ] {
            assert!(matches!(
                validate_relocation_shape(kind, encoding, width, addend, implicit),
                Err(SafeArtifactLoadError::UnsupportedRelocationShape { .. })
            ));
        }
        validate_relocation_shape(
            RelocationKind::PltRelative,
            RelocationEncoding::X86Branch,
            32,
            -4,
            false,
        )
        .expect("one exact explicit relocation shape");

        for class in [
            RelocationTargetClass::LocalMaterial,
            RelocationTargetClass::External,
            RelocationTargetClass::Undefined,
            RelocationTargetClass::Section,
            RelocationTargetClass::Absolute,
            RelocationTargetClass::Unknown,
        ] {
            assert!(matches!(
                validate_relocation_target(class),
                Err(SafeArtifactLoadError::UnsupportedRelocationTarget { class: actual })
                    if actual == class
            ));
        }
        validate_relocation_target(RelocationTargetClass::LocalText)
            .expect("same-artifact text target is admitted");
    }

    fn bounds_input(identity: NativeFunctionIdentity) -> RelocationBoundsInput {
        RelocationBoundsInput {
            definition: identity,
            definition_offset: 0,
            code_size: 100,
            section: 1,
            section_offset: 0,
            section_size: 100,
            map_offset: 0,
            text_size: 100,
            target_map_offset: 16,
            addend: -4,
        }
    }

    #[test]
    fn relocation_checks_definition_section_map_and_range_bounds_independently() {
        let identity = mixed_fixture().manifest().definitions()[0].identity();

        let mut input = bounds_input(identity);
        input.definition_offset = input.code_size - 1;
        input.section_offset = input.definition_offset;
        input.section_size = 200;
        input.text_size = 200;
        assert!(
            input.section_offset + RELOCATION_FIELD_BYTES <= input.section_size,
            "definition-only mutation remains inside its source section"
        );
        assert!(
            input.map_offset + input.section_offset + RELOCATION_FIELD_BYTES <= input.text_size,
            "definition-only mutation remains inside the complete text map"
        );
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationDefinitionBounds {
                offset: 99,
                end: 103,
                code_size: 100,
                ..
            })
        ));
        let mut input = bounds_input(identity);
        input.definition_offset = usize::MAX;
        input.code_size = usize::MAX;
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationDefinitionBounds {
                offset: usize::MAX,
                end: usize::MAX,
                ..
            })
        ));

        let mut input = bounds_input(identity);
        input.section_offset = input.section_size - 1;
        input.text_size = 200;
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationSectionBounds {
                offset: 99,
                end: 103,
                section_size: 100,
                ..
            })
        ));
        let mut input = bounds_input(identity);
        input.section_offset = usize::MAX;
        input.section_size = usize::MAX;
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationSectionBounds {
                offset: usize::MAX,
                end: usize::MAX,
                ..
            })
        ));

        let mut input = bounds_input(identity);
        input.map_offset = input.text_size - 1;
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationMapBounds {
                offset: 99,
                end: 103,
                text_size: 100,
            })
        ));
        let mut input = bounds_input(identity);
        input.map_offset = usize::MAX;
        input.text_size = usize::MAX;
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationMapBounds {
                offset: usize::MAX,
                end: usize::MAX,
                ..
            })
        ));

        let mut input = bounds_input(identity);
        input.target_map_offset =
            usize::try_from(i64::from(i32::MAX) + 16).expect("test target offset fits usize");
        assert!(matches!(
            plan_relocation_bounds(input),
            Err(SafeArtifactLoadError::RelocationRange)
        ));
    }

    fn test_section(index: usize, size: usize, alignment: usize) -> SectionPlan {
        SectionPlan {
            index: SectionIndex(index),
            map: ArtifactMapKind::Text,
            object_offset: 0,
            size,
            alignment,
            map_offset: 0,
            verified_alignment: None,
        }
    }

    #[test]
    fn checked_layout_and_actual_alignment_reject_every_overflow_class() {
        let mut page_overflow = [test_section(1, usize::MAX, 1)];
        assert!(matches!(
            layout_sections(&mut page_overflow, ArtifactMapKind::Text, 4_096),
            Err(SafeArtifactLoadError::PageRoundingOverflow {
                map: ArtifactMapKind::Text
            })
        ));

        let mut layout_overflow = [test_section(1, usize::MAX - 1, 1), test_section(2, 2, 1)];
        assert!(matches!(
            layout_sections(&mut layout_overflow, ArtifactMapKind::Text, 1),
            Err(SafeArtifactLoadError::LayoutOverflow { section: 2, .. })
        ));

        let mut plan = BuildPlan {
            sections: vec![test_section(1, 1, 8)],
            definitions: Vec::new(),
            materials: Vec::new(),
            coverage: Vec::new(),
            patches: Vec::new(),
            text: MapLayout::absent(),
            material: MapLayout::absent(),
            scratch_peak_bytes: 0,
        };
        assert!(matches!(
            validate_actual_alignments(&mut plan, 1, None, 4_096),
            Err(SafeArtifactLoadError::ActualMapAlignment {
                map: ArtifactMapKind::Text,
                page_size: 4_096,
            })
        ));
        plan.sections[0].map_offset = 1;
        assert!(matches!(
            validate_actual_alignments(&mut plan, 4_096, None, 4_096),
            Err(SafeArtifactLoadError::ActualSectionAlignment {
                section: 1,
                alignment: 8,
            })
        ));
        plan.sections[0].map_offset = 1;
        assert!(matches!(
            validate_actual_alignments(&mut plan, usize::MAX, None, 1),
            Err(SafeArtifactLoadError::ActualAddressOverflow { section: 1 })
        ));
    }

    #[test]
    fn coverage_rejects_gap_overlap_and_empty_ranges_or_sections() {
        let sections = [test_section(1, 8, 1), test_section(2, 0, 1)];
        let mut gap = [CoverageRange {
            section: SectionIndex(1),
            start: 1,
            end: 8,
        }];
        assert!(matches!(
            validate_coverage(&sections, &mut gap),
            Err(SafeArtifactLoadError::UnownedAllocatedBytes {
                section: 1,
                start: 0,
                end: 1,
            })
        ));

        let mut overlap = [
            CoverageRange {
                section: SectionIndex(1),
                start: 0,
                end: 5,
            },
            CoverageRange {
                section: SectionIndex(1),
                start: 4,
                end: 8,
            },
        ];
        assert!(matches!(
            validate_coverage(&sections, &mut overlap),
            Err(SafeArtifactLoadError::OverlappingAllocatedBytes {
                section: 1,
                offset: 4,
            })
        ));

        let mut empty_range = [
            CoverageRange {
                section: SectionIndex(1),
                start: 0,
                end: 8,
            },
            CoverageRange {
                section: SectionIndex(2),
                start: 0,
                end: 0,
            },
        ];
        assert!(matches!(
            validate_coverage(&sections, &mut empty_range),
            Err(SafeArtifactLoadError::ZeroSizedAllocatedSection { section: 2 })
        ));

        let mut empty_range = [CoverageRange {
            section: SectionIndex(1),
            start: 0,
            end: 0,
        }];
        assert!(matches!(
            validate_coverage(&sections[..1], &mut empty_range),
            Err(SafeArtifactLoadError::EmptyOwnedRange {
                section: 1,
                offset: 0,
            })
        ));
    }

    struct PanicOnDrop;

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("injected dependency drop unwind");
        }
    }

    #[test]
    fn tracked_owner_contains_dependency_drop_unwinds() {
        let accounting = ArtifactAccountingScope::new();
        let before = accounting.snapshot();
        drop(TrackedMap::new(
            accounting.clone(),
            PanicOnDrop,
            ArtifactMapKind::Text,
            1,
        ));
        let delta = counter_delta(before, accounting.snapshot());
        assert_eq!(delta.maps_created, 1);
        assert_eq!(delta.contained_dependency_unwinds, 1);
        assert_eq!(delta.proven_map_drop_completions, 0);
        assert_eq!(delta.proven_mapped_bytes_retired, 0);
        assert_eq!(delta.unconfirmed_map_reclaims, 1);
        assert_eq!(delta.unconfirmed_mapped_bytes, 1);
        assert_map_terminal_conservation(delta, 0, 0);
    }

    #[test]
    fn draft_construction_and_successful_load_have_distinct_terminals() {
        let hooks = TestHooks::failing_at(LoadStage::DraftConstructed);
        let before = hooks.accounting_snapshot();
        let (object, manifest) = mixed_fixture().into_parts();

        assert!(matches!(
            load_parts_with_hooks(object, manifest, &hooks),
            Err(SafeArtifactLoadError::InjectedFailure {
                stage: LoadStage::DraftConstructed,
            })
        ));

        let delta = counter_delta(before, hooks.accounting_snapshot());
        assert_load_terminal_conservation(delta);
        assert_final_owner_terminal_conservation(delta, 0);
        assert_map_terminal_conservation(delta, 0, 0);
        assert_eq!(delta.load_attempts, 1);
        assert_eq!(delta.build_failures, 1);
        assert_eq!(delta.successful_loads, 0);
        assert_eq!(delta.drafts_constructed, 1);
        assert_eq!(delta.final_owner_drops, 1);
    }

    #[test]
    fn protection_transition_records_unconfirmed_reclaim_after_dependency_unwind() {
        let accounting = ArtifactAccountingScope::new();
        let before = accounting.snapshot();
        let map = TrackedMap::new(
            accounting.clone(),
            MmapMut::map_anon(1).expect("test anonymous map"),
            ArtifactMapKind::Text,
            page_size::get(),
        );
        let result = transition_map(map, |_| -> io::Result<Mmap> {
            panic!("injected protection transition unwind")
        });
        assert!(matches!(
            result,
            Err(SafeArtifactLoadError::DependencyUnwind {
                map: ArtifactMapKind::Text,
            })
        ));
        let delta = counter_delta(before, accounting.snapshot());
        assert_map_terminal_conservation(delta, 0, 0);
        assert_eq!(
            delta,
            ArtifactAccountingSnapshot {
                maps_created: 1,
                mapped_bytes_created: 4_096,
                unconfirmed_map_reclaims: 1,
                unconfirmed_mapped_bytes: 4_096,
                contained_dependency_unwinds: 1,
                ..ArtifactAccountingSnapshot::default()
            }
        );
    }

    #[test]
    fn protection_transition_error_records_proven_drop_completion() {
        let accounting = ArtifactAccountingScope::new();
        let before = accounting.snapshot();
        let map = TrackedMap::new(
            accounting.clone(),
            MmapMut::map_anon(1).expect("test anonymous map"),
            ArtifactMapKind::Text,
            page_size::get(),
        );
        let result = transition_map(map, |_| {
            Err(io::Error::other("injected protection transition error"))
        });
        assert!(matches!(
            result,
            Err(SafeArtifactLoadError::Protection {
                map: ArtifactMapKind::Text,
                ..
            })
        ));
        let delta = counter_delta(before, accounting.snapshot());
        assert_map_terminal_conservation(delta, 0, 0);
        assert_eq!(delta.maps_created, 1);
        assert_eq!(delta.mapped_bytes_created, 4_096);
        assert_eq!(delta.proven_map_drop_completions, 1);
        assert_eq!(delta.proven_mapped_bytes_retired, 4_096);
        assert_eq!(delta.unconfirmed_map_reclaims, 0);
        assert_eq!(delta.contained_dependency_unwinds, 0);
    }

    #[test]
    fn accounting_saturates_consistently_and_rejects_conservation_claims() {
        let accounting = ArtifactAccountingScope::new();
        accounting.update(|snapshot| {
            snapshot.maps_created = u64::MAX;
            snapshot.mapped_bytes_created = u64::MAX - 1;
        });

        accounting.record_map_creation(1);
        let saturated = accounting.snapshot();
        assert_eq!(saturated.maps_created, u64::MAX);
        assert_eq!(saturated.mapped_bytes_created, u64::MAX);
        assert!(saturated.saturated);
        assert!(!saturated.load_terminals_conserve());
        assert!(!saturated.final_owner_terminals_conserve(0));
        assert!(!saturated.map_terminals_conserve(0, 0));

        accounting.record_map_creation(1);
        let still_saturated = accounting.snapshot();
        assert_eq!(still_saturated.maps_created, u64::MAX);
        assert_eq!(still_saturated.mapped_bytes_created, u64::MAX);
        assert!(still_saturated.saturated);
    }

    fn read_u16(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().expect("u16 field"))
    }

    fn read_u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32 field"))
    }

    fn read_u64(bytes: &[u8], offset: usize) -> u64 {
        u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("u64 field"))
    }

    fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u8(bytes: &mut [u8], offset: usize, value: u8) {
        bytes[offset] = value;
    }

    fn section_index(bytes: &[u8], name: &str) -> SectionIndex {
        let file = object::File::parse(bytes).expect("fixture object parses");
        file.section_by_name(name)
            .unwrap_or_else(|| panic!("fixture section {name}"))
            .index()
    }

    #[test]
    fn raw_fixture_closure_requires_one_to_one_relocation_consumption() {
        let artifact = mixed_fixture();
        let mut closure =
            validate_raw_elf64(artifact.object(), artifact.manifest()).expect("raw ELF closure");
        assert_eq!(closure.relocations.len(), 3);
        let inventory = closure.relocations.clone();
        let first = inventory[0];
        closure
            .consume_relocation(
                first.source,
                first.offset,
                first.symbol,
                first.relocation_type,
                first.addend,
            )
            .expect("first raw relocation consumes once");
        assert!(matches!(
            closure.consume_relocation(
                first.source,
                first.offset,
                first.symbol,
                first.relocation_type,
                first.addend,
            ),
            Err(SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Inventory,
                ..
            })
        ));
        assert!(matches!(
            closure.finish(),
            Err(SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::NotConsumed,
                ..
            })
        ));

        let mut closure =
            validate_raw_elf64(artifact.object(), artifact.manifest()).expect("raw ELF closure");
        for relocation in inventory {
            closure
                .consume_relocation(
                    relocation.source,
                    relocation.offset,
                    relocation.symbol,
                    relocation.relocation_type,
                    relocation.addend,
                )
                .expect("each raw relocation consumes exactly once");
        }
        closure.finish().expect("raw relocation inventory closes");
    }

    fn section_header_offset(bytes: &[u8], section: SectionIndex) -> usize {
        let table = usize::try_from(read_u64(bytes, 40)).expect("section table offset fits");
        let entry_size = usize::from(read_u16(bytes, 58));
        table
            .checked_add(
                section
                    .0
                    .checked_mul(entry_size)
                    .expect("section index fits"),
            )
            .expect("section header offset fits")
    }

    fn set_section_type(bytes: &mut [u8], section: SectionIndex, section_type: u32) {
        let header = section_header_offset(bytes, section);
        write_u32(bytes, header + 4, section_type);
    }

    fn set_section_flags(bytes: &mut [u8], section: SectionIndex, flags: u64) {
        let header = section_header_offset(bytes, section);
        write_u64(bytes, header + 8, flags);
    }

    fn set_section_address(bytes: &mut [u8], section: SectionIndex, address: u64) {
        let header = section_header_offset(bytes, section);
        write_u64(bytes, header + 16, address);
    }

    fn set_section_alignment(bytes: &mut [u8], section: SectionIndex, alignment: u64) {
        let header = section_header_offset(bytes, section);
        write_u64(bytes, header + 48, alignment);
    }

    fn set_section_name(bytes: &mut [u8], section: SectionIndex, name: u32) {
        let header = section_header_offset(bytes, section);
        write_u32(bytes, header, name);
    }

    fn set_section_offset(bytes: &mut [u8], section: SectionIndex, offset: u64) {
        let header = section_header_offset(bytes, section);
        write_u64(bytes, header + 24, offset);
    }

    fn set_section_size(bytes: &mut [u8], section: SectionIndex, size: u64) {
        let header = section_header_offset(bytes, section);
        write_u64(bytes, header + 32, size);
    }

    fn set_section_link(bytes: &mut [u8], section: SectionIndex, link: u32) {
        let header = section_header_offset(bytes, section);
        write_u32(bytes, header + 40, link);
    }

    fn set_section_info(bytes: &mut [u8], section: SectionIndex, info: u32) {
        let header = section_header_offset(bytes, section);
        write_u32(bytes, header + 44, info);
    }

    fn set_section_entry_size(bytes: &mut [u8], section: SectionIndex, entry_size: u64) {
        let header = section_header_offset(bytes, section);
        write_u64(bytes, header + 56, entry_size);
    }

    fn mutated_error(
        mutate: impl FnOnce(&mut Vec<u8>),
        hooks: &impl LoaderHooks,
    ) -> SafeArtifactLoadError {
        let (mut object, manifest) = mixed_fixture().into_parts();
        mutate(&mut object);
        let manifest = rebind_manifest(&object, &manifest);
        load_parts_with_hooks(object, manifest, hooks).expect_err("mutation must fail closed")
    }

    fn raw_mutated_error(mutate: impl FnOnce(&mut Vec<u8>)) -> SafeArtifactLoadError {
        let hooks = TestHooks::recording();
        let before = hooks.accounting_snapshot();
        let error = mutated_error(mutate, &hooks);
        let delta = counter_delta(before, hooks.accounting_snapshot());
        assert_eq!(delta.maps_created, 0, "raw closure must precede mapping");
        assert_eq!(
            delta.mapped_bytes_created, 0,
            "raw closure must precede mapped-byte ownership"
        );
        assert_eq!(
            hooks.page_requests(),
            0,
            "raw closure must precede target-page acquisition"
        );
        error
    }

    #[test]
    fn raw_header_and_file_envelope_mutations_fail_before_maps() {
        type Mutation = Box<dyn FnOnce(&mut Vec<u8>)>;
        let cases: Vec<(Mutation, RawElfHeaderProblem)> = vec![
            (
                Box::new(|object| write_u8(object, 7, object::elf::ELFOSABI_GNU)),
                RawElfHeaderProblem::Identification,
            ),
            (
                Box::new(|object| write_u32(object, 20, 0)),
                RawElfHeaderProblem::Target,
            ),
            (
                Box::new(|object| write_u64(object, 32, 64)),
                RawElfHeaderProblem::ProgramTable,
            ),
            (
                Box::new(|object| write_u16(object, 52, 63)),
                RawElfHeaderProblem::SectionTable,
            ),
            (
                Box::new(|object| write_u16(object, 58, 63)),
                RawElfHeaderProblem::SectionTable,
            ),
            (
                Box::new(|object| write_u16(object, 60, 0)),
                RawElfHeaderProblem::SectionTable,
            ),
            (
                Box::new(|object| write_u16(object, 62, 0)),
                RawElfHeaderProblem::SectionTable,
            ),
            (
                Box::new(|object| object.push(0)),
                RawElfHeaderProblem::FileEnvelope,
            ),
            (
                Box::new(|object| {
                    let section_table =
                        usize::try_from(read_u64(object, 40)).expect("section table offset fits");
                    write_u8(object, section_table - 1, 1);
                }),
                RawElfHeaderProblem::FileEnvelope,
            ),
        ];
        for (mutate, problem) in cases {
            assert!(matches!(
                raw_mutated_error(mutate),
                SafeArtifactLoadError::RawElfHeader {
                    problem: actual,
                } if actual == problem
            ));
        }
    }

    #[test]
    fn raw_section_type_table_and_string_mutations_fail_before_maps() {
        for section_type in [
            object::elf::SHT_DYNSYM,
            object::elf::SHT_DYNAMIC,
            object::elf::SHT_REL,
            object::elf::SHT_RELR,
            object::elf::SHT_CREL,
        ] {
            assert!(matches!(
                raw_mutated_error(|object| {
                    let note = section_index(object, ".note.GNU-stack");
                    set_section_type(object, note, section_type);
                }),
                SafeArtifactLoadError::RawElfSection {
                    problem: RawElfSectionProblem::UnsupportedType,
                    ..
                }
            ));
        }

        assert!(matches!(
            raw_mutated_error(|object| {
                let note = section_index(object, ".note.GNU-stack");
                set_section_type(object, note, object::elf::SHT_SYMTAB);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::SymtabCardinality,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let note = section_index(object, ".note.GNU-stack");
                set_section_type(object, note, object::elf::SHT_STRTAB);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::StrtabCardinality,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let strtab = section_index(object, ".strtab");
                let shstrtab = section_index(object, ".shstrtab");
                let shstrtab_name = read_u32(object, section_header_offset(object, shstrtab));
                set_section_name(object, strtab, shstrtab_name);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::ShstrtabCardinality,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let symtab = section_index(object, ".symtab");
                set_section_entry_size(object, symtab, 0);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::UnsupportedFields,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let text = object::File::parse(object.as_slice())
                    .expect("fixture parses")
                    .sections()
                    .find(|section| section.name().is_ok_and(|name| name.starts_with(".text")))
                    .expect("fixture text")
                    .index();
                set_section_size(object, text, 0);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::ZeroSizedAllocated,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let note = section_index(object, ".note.GNU-stack");
                let offset = read_u64(object, section_header_offset(object, note) + 24);
                set_section_offset(object, note, offset + 1);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::FileEnvelope,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let text = object::File::parse(object.as_slice())
                    .expect("fixture parses")
                    .sections()
                    .find(|section| section.name().is_ok_and(|name| name.starts_with(".text")))
                    .expect("fixture text")
                    .index();
                set_section_offset(object, text, 64);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::FileEnvelope,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let text = object::File::parse(object.as_slice())
                    .expect("fixture parses")
                    .sections()
                    .find(|section| section.name().is_ok_and(|name| name.starts_with(".text")))
                    .expect("fixture text")
                    .index();
                set_section_name(object, text, u32::MAX);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::Name,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let shstrtab = section_index(object, ".shstrtab");
                let header = section_header_offset(object, shstrtab);
                let offset = usize::try_from(read_u64(object, header + 24))
                    .expect("string table offset fits");
                let size =
                    usize::try_from(read_u64(object, header + 32)).expect("string table size fits");
                write_u8(object, offset + size - 1, 1);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::Name,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let strtab = section_index(object, ".strtab");
                let header = section_header_offset(object, strtab);
                let offset = usize::try_from(read_u64(object, header + 24))
                    .expect("string table offset fits");
                let size =
                    usize::try_from(read_u64(object, header + 32)).expect("string table size fits");
                write_u8(object, offset + size - 1, 1);
            }),
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::UnsupportedFields,
                ..
            }
        ));
    }

    #[test]
    fn raw_symbol_mutations_fail_before_maps() {
        type Mutation = Box<dyn FnOnce(&mut Vec<u8>)>;
        let cases: Vec<(Mutation, RawElfSymbolProblem)> = vec![
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u32(object, entry, 0);
                }),
                RawElfSymbolProblem::UnnamedAlias,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    let file_entry = symbol_table_entry_offset(object, file_symbol(object));
                    let file_name = read_u32(object, file_entry);
                    write_u32(object, entry, file_name);
                }),
                RawElfSymbolProblem::UnexpectedAlias,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    let binding = object[entry + 4] >> 4;
                    write_u8(
                        object,
                        entry + 4,
                        (binding << 4) | object::elf::STT_GNU_IFUNC,
                    );
                }),
                RawElfSymbolProblem::Ifunc,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u8(object, entry + 5, object::elf::STV_HIDDEN);
                }),
                RawElfSymbolProblem::Visibility,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u8(
                        object,
                        entry + 4,
                        (object::elf::STB_WEAK << 4) | object::elf::STT_FUNC,
                    );
                }),
                RawElfSymbolProblem::Binding,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    let binding = object[entry + 4] >> 4;
                    write_u8(object, entry + 4, (binding << 4) | object::elf::STT_TLS);
                }),
                RawElfSymbolProblem::Type,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u16(object, entry + 6, object::elf::SHN_UNDEF);
                }),
                RawElfSymbolProblem::Undefined,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u16(object, entry + 6, object::elf::SHN_COMMON);
                }),
                RawElfSymbolProblem::Common,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u16(object, entry + 6, object::elf::SHN_ABS);
                }),
                RawElfSymbolProblem::ReservedSection,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    let strtab = section_index(object, ".strtab");
                    let strtab_header = section_header_offset(object, strtab);
                    let size = u32::try_from(read_u64(object, strtab_header + 32))
                        .expect("fixture string table size fits u32");
                    write_u32(object, entry, size);
                }),
                RawElfSymbolProblem::Name,
            ),
            (
                Box::new(|object| {
                    let symbol = first_definition_symbol(object);
                    let entry = symbol_table_entry_offset(object, symbol);
                    write_u64(object, entry + 16, 0);
                }),
                RawElfSymbolProblem::ManifestShape,
            ),
        ];
        for (mutate, problem) in cases {
            assert!(matches!(
                raw_mutated_error(mutate),
                SafeArtifactLoadError::RawElfSymbol {
                    problem: actual,
                    ..
                } if actual == problem
            ));
        }

        assert!(matches!(
            raw_mutated_error(|object| {
                let symbol = file_symbol(object);
                let entry = symbol_table_entry_offset(object, symbol);
                write_u16(object, entry + 6, object::elf::SHN_UNDEF);
            }),
            SafeArtifactLoadError::RawElfSymbol {
                problem: RawElfSymbolProblem::Undefined,
                ..
            }
        ));
    }

    #[test]
    fn raw_rela_link_source_name_and_cardinality_mutations_fail_before_maps() {
        assert!(matches!(
            raw_mutated_error(|object| {
                let rela = object::File::parse(object.as_slice())
                    .expect("fixture parses")
                    .sections()
                    .find(|section| {
                        read_u32(object, section_header_offset(object, section.index()) + 4)
                            == object::elf::SHT_RELA
                    })
                    .expect("fixture RELA")
                    .index();
                let strtab = section_index(object, ".strtab");
                set_section_link(
                    object,
                    rela,
                    u32::try_from(strtab.0).expect("section index fits u32"),
                );
            }),
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Link,
                ..
            }
        ));
        for source in [None, Some(".rodata")] {
            assert!(matches!(
                raw_mutated_error(|object| {
                    let rela = object::File::parse(object.as_slice())
                        .expect("fixture parses")
                        .sections()
                        .find(|section| {
                            read_u32(object, section_header_offset(object, section.index()) + 4)
                                == object::elf::SHT_RELA
                        })
                        .expect("fixture RELA")
                        .index();
                    let info = source.map_or(0, |name| {
                        u32::try_from(section_index(object, name).0)
                            .expect("section index fits u32")
                    });
                    set_section_info(object, rela, info);
                }),
                SafeArtifactLoadError::RawElfRelocation {
                    problem: RawElfRelocationProblem::Source,
                    ..
                }
            ));
        }
        assert!(matches!(
            raw_mutated_error(|object| {
                let relas = object::File::parse(object.as_slice())
                    .expect("fixture parses")
                    .sections()
                    .filter(|section| {
                        read_u32(object, section_header_offset(object, section.index()) + 4)
                            == object::elf::SHT_RELA
                    })
                    .map(|section| section.index())
                    .take(2)
                    .collect::<Vec<_>>();
                let first_info = read_u32(object, section_header_offset(object, relas[0]) + 44);
                set_section_info(object, relas[1], first_info);
            }),
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::DuplicateSource,
                ..
            }
        ));
        assert!(matches!(
            raw_mutated_error(|object| {
                let rela = object::File::parse(object.as_slice())
                    .expect("fixture parses")
                    .sections()
                    .find(|section| {
                        read_u32(object, section_header_offset(object, section.index()) + 4)
                            == object::elf::SHT_RELA
                    })
                    .expect("fixture RELA")
                    .index();
                let symtab = section_index(object, ".symtab");
                let symtab_name = read_u32(object, section_header_offset(object, symtab));
                set_section_name(object, rela, symtab_name);
            }),
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Name,
                ..
            }
        ));
    }

    #[test]
    fn identity_parse_and_target_validation_precede_allocation() {
        let (mut object, manifest) = mixed_fixture().into_parts();
        let last = object.len() - 1;
        object[last] ^= 1;
        let hooks = TestHooks::recording();
        let before = hooks.accounting_snapshot();
        assert!(matches!(
            load_parts_with_hooks(object, manifest, &hooks),
            Err(SafeArtifactLoadError::Manifest(
                ArtifactManifestError::ObjectDigestMismatch { .. }
            ))
        ));
        let delta = counter_delta(before, hooks.accounting_snapshot());
        assert_eq!(delta.load_attempts, 1);
        assert_eq!(delta.build_failures, 1);
        assert_eq!(delta.successful_loads, 0);
        assert_eq!(delta.drafts_constructed, 0);
        assert_eq!(delta.maps_created, 0);
        assert_eq!(delta.scratch_owners_received, 1);
        assert_eq!(delta.scratch_owners_retired, 1);
        assert_eq!(delta.object_bytes_received, 6_440);
        assert_eq!(delta.object_bytes_retired, 6_440);

        let (mut object, manifest) = mixed_fixture().into_parts();
        object.truncate(16);
        let manifest = rebind_manifest(&object, &manifest);
        let hooks = TestHooks::recording();
        let before = hooks.accounting_snapshot();
        assert!(matches!(
            load_parts_with_hooks(object, manifest, &hooks),
            Err(SafeArtifactLoadError::RawElfHeader {
                problem: RawElfHeaderProblem::Identification,
            })
        ));
        assert_eq!(
            counter_delta(before, hooks.accounting_snapshot()).maps_created,
            0
        );

        let error = mutated_error(
            |object| write_u16(object, 18, object::elf::EM_386),
            &TestHooks::recording(),
        );
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfHeader {
                problem: RawElfHeaderProblem::Target,
            }
        ));

        let (object, manifest) = mixed_fixture().into_parts();
        let mut dimensions = manifest.key().dimensions().clone();
        dimensions.target.triple = "aarch64-unknown-linux-gnu".to_owned();
        let key = PersistentArtifactKey::try_new(
            dreamvm_ir::BeamSourceIdentity::RawBeam(manifest.key().beam()),
            dimensions,
        )
        .expect("foreign target remains a persistent test key");
        let foreign = ArtifactManifest::try_new(
            key,
            ArtifactObjectIdentity::from_bytes(&object),
            manifest.abi(),
            manifest.definitions().to_vec(),
            manifest.rejected_entries().to_vec(),
            manifest.relocations().to_vec(),
        )
        .expect("foreign target manifest remains structurally closed");
        assert!(matches!(
            load_parts_with_hooks(object, foreign, &TestHooks::recording()),
            Err(SafeArtifactLoadError::UnsupportedTarget)
        ));
    }

    #[test]
    fn target_page_and_section_alignment_mutations_fail_before_maps() {
        let hooks = TestHooks::with_page_size(0);
        let error = mutated_error(
            |object| {
                let section = section_index(object, ".rodata");
                set_section_flags(
                    object,
                    section,
                    u64::from(object::elf::SHF_ALLOC | object::elf::SHF_WRITE),
                );
            },
            &hooks,
        );
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfSection {
                problem: RawElfSectionProblem::UnsupportedFields,
                ..
            }
        ));
        assert_eq!(
            hooks.page_requests(),
            0,
            "closed section inventory precedes target-page acquisition"
        );

        for page_size in [0, 3] {
            let (object, manifest) = mixed_fixture().into_parts();
            let hooks = TestHooks::with_page_size(page_size);
            let before = hooks.accounting_snapshot();
            assert!(matches!(
                load_parts_with_hooks(object, manifest, &hooks),
                Err(SafeArtifactLoadError::InvalidTargetPageSize { page_size: actual })
                    if actual == page_size
            ));
            assert_eq!(hooks.page_requests(), 1);
            assert_eq!(
                counter_delta(before, hooks.accounting_snapshot()).maps_created,
                0
            );
        }

        for alignment in [0, 3] {
            let error = raw_mutated_error(|object| {
                let section = section_index(object, ".rodata");
                set_section_alignment(object, section, alignment);
            });
            assert!(matches!(
                error,
                SafeArtifactLoadError::RawElfSection {
                    problem: RawElfSectionProblem::UnsupportedFields,
                    ..
                }
            ));
        }

        let hooks = TestHooks::with_page_size(32);
        let before = hooks.accounting_snapshot();
        let error = mutated_error(
            |object| {
                let section = section_index(object, ".rodata");
                set_section_alignment(object, section, 64);
            },
            &hooks,
        );
        assert!(matches!(
            error,
            SafeArtifactLoadError::SectionAlignment {
                alignment: 64,
                problem: SectionAlignmentProblem::ExceedsTargetPage,
                ..
            }
        ));
        assert_eq!(hooks.page_requests(), 1);
        assert_eq!(
            counter_delta(before, hooks.accounting_snapshot()).maps_created,
            0
        );
    }

    #[test]
    fn complete_allocated_section_inventory_rejects_every_excluded_family() {
        let alloc = u64::from(object::elf::SHF_ALLOC);

        type ObjectMutation = Box<dyn FnOnce(&mut Vec<u8>)>;
        type ErrorPredicate = fn(&SafeArtifactLoadError) -> bool;
        let cases: Vec<(ObjectMutation, ErrorPredicate)> = vec![
            (
                Box::new(move |object| {
                    let section = section_index(object, ".rodata");
                    set_section_flags(object, section, alloc | u64::from(object::elf::SHF_WRITE));
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedFields,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(move |object| {
                    let section = section_index(object, ".rodata");
                    set_section_type(object, section, object::elf::SHT_NOBITS);
                    set_section_flags(object, section, alloc);
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedType,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(move |object| {
                    let section = section_index(object, ".rodata");
                    set_section_flags(object, section, alloc | u64::from(object::elf::SHF_TLS));
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedFields,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(move |object| {
                    let section = section_index(object, ".rodata");
                    set_section_type(object, section, object::elf::SHT_X86_64_UNWIND);
                    set_section_flags(object, section, alloc);
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedType,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(move |object| {
                    let file = object::File::parse(object.as_slice()).expect("fixture parses");
                    let section = file
                        .sections()
                        .find(|section| {
                            section.size() == 0
                                && section.name().is_ok_and(|name| !name.is_empty())
                                && is_elf_allocated(section.flags()) == Ok(false)
                        })
                        .expect("fixture has an empty nonallocated section")
                        .index();
                    set_section_flags(object, section, alloc);
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::ZeroSizedAllocated,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(move |object| {
                    let section = section_index(object, ".rodata");
                    set_section_flags(object, section, alloc | u64::from(object::elf::SHF_MERGE));
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedFields,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(|object| {
                    let section = section_index(object, ".rodata");
                    set_section_address(object, section, 1);
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedFields,
                            ..
                        }
                    )
                },
            ),
            (
                Box::new(|object| {
                    let text_sections = {
                        let file =
                            object::File::parse(object.as_slice()).expect("fixture object parses");
                        file.sections()
                            .filter(|section| {
                                section.name().is_ok_and(|name| name.starts_with(".text"))
                            })
                            .map(|section| section.index())
                            .collect::<Vec<_>>()
                    };
                    for section in text_sections {
                        set_section_flags(object, section, 0);
                    }
                }),
                |error| {
                    matches!(
                        error,
                        SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::NoteCardinality,
                            ..
                        } | SafeArtifactLoadError::RawElfSection {
                            problem: RawElfSectionProblem::UnsupportedFields,
                            ..
                        }
                    )
                },
            ),
        ];

        for (mutate, accepts) in cases {
            let error = raw_mutated_error(mutate);
            assert!(accepts(&error), "unexpected inventory error: {error:?}");
        }
    }

    fn symbol_table_entry_offset(bytes: &[u8], symbol: SymbolIndex) -> usize {
        let symtab = section_index(bytes, ".symtab");
        let header = section_header_offset(bytes, symtab);
        let table_offset =
            usize::try_from(read_u64(bytes, header + 24)).expect("symbol table offset fits");
        let entry_size =
            usize::try_from(read_u64(bytes, header + 56)).expect("symbol entry size fits");
        table_offset
            .checked_add(symbol.0.checked_mul(entry_size).expect("symbol index fits"))
            .expect("symbol entry offset fits")
    }

    fn first_definition_symbol(bytes: &[u8]) -> SymbolIndex {
        let manifest = mixed_fixture().manifest().clone();
        let name =
            ArtifactFunctionSymbol::new(manifest.artifact(), manifest.definitions()[0].identity())
                .linker_name();
        object::File::parse(bytes)
            .expect("fixture object parses")
            .symbol_by_name(&name)
            .expect("fixture definition symbol")
            .index()
    }

    fn file_symbol(bytes: &[u8]) -> SymbolIndex {
        object::File::parse(bytes)
            .expect("fixture object parses")
            .symbols()
            .find(|symbol| symbol.kind() == SymbolKind::File)
            .expect("fixture file symbol")
            .index()
    }

    fn mutate_file_symbol_digest(bytes: &mut [u8]) {
        let entry = symbol_table_entry_offset(bytes, file_symbol(bytes));
        let string_offset =
            usize::try_from(read_u32(bytes, entry)).expect("file-symbol string offset fits usize");
        let strtab = section_index(bytes, ".strtab");
        let strtab_header = section_header_offset(bytes, strtab);
        let strtab_offset = usize::try_from(read_u64(bytes, strtab_header + 24))
            .expect("fixture string-table offset fits usize");
        let name_offset = strtab_offset
            .checked_add(string_offset)
            .expect("file-symbol name offset fits");
        assert_eq!(&bytes[name_offset..name_offset + 8], b"dreamvm-");
        let digest_offset = name_offset + 8;
        bytes[digest_offset] = if bytes[digest_offset] == b'0' {
            b'1'
        } else {
            b'0'
        };
    }

    fn move_file_symbol(bytes: &mut [u8], undefined: bool) {
        let file_symbol = {
            let file = object::File::parse(&*bytes).expect("fixture object parses");
            file.symbols()
                .find(|symbol| symbol.kind() == SymbolKind::File)
                .expect("fixture file symbol")
                .index()
        };
        let entry = symbol_table_entry_offset(bytes, file_symbol);
        if undefined {
            write_u16(bytes, entry + 6, object::elf::SHN_UNDEF);
        } else {
            let material = section_index(bytes, ".rodata");
            write_u16(
                bytes,
                entry + 6,
                u16::try_from(material.0).expect("fixture section index fits u16"),
            );
        }
    }

    #[test]
    fn named_undefined_and_unexpected_allocated_symbols_fail_closed() {
        let error = raw_mutated_error(|object| mutate_file_symbol_digest(object));
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfSymbol {
                problem: RawElfSymbolProblem::ManifestShape,
                ..
            }
        ));

        let error = raw_mutated_error(|object| move_file_symbol(object, true));
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfSymbol {
                problem: RawElfSymbolProblem::Undefined,
                ..
            }
        ));

        let error = raw_mutated_error(|object| move_file_symbol(object, false));
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfSymbol {
                problem: RawElfSymbolProblem::ManifestShape,
                ..
            }
        ));
    }

    fn relocation_entry_offset(
        bytes: &[u8],
        manifest: &ArtifactManifest,
        wanted: ArtifactRelocation,
    ) -> usize {
        let file = object::File::parse(bytes).expect("fixture object parses");
        let source_name =
            ArtifactFunctionSymbol::new(manifest.artifact(), wanted.source()).linker_name();
        let source = file
            .symbol_by_name(&source_name)
            .expect("relocation source symbol");
        let source_section = source.section_index().expect("source section");
        let wanted_offset = source
            .address()
            .checked_add(wanted.offset())
            .expect("relocation source offset fits");
        let section = file
            .sections()
            .find(|section| {
                let header = section_header_offset(bytes, section.index());
                read_u32(bytes, header + 4) == object::elf::SHT_RELA
                    && read_u32(bytes, header + 44)
                        == u32::try_from(source_section.0).expect("section index fits u32")
            })
            .expect("fixture relocation section");
        let (file_offset, file_size) = section.file_range().expect("relocation file range");
        let file_offset = usize::try_from(file_offset).expect("relocation file offset fits");
        let entry_size = usize::try_from(read_u64(
            bytes,
            section_header_offset(bytes, section.index()) + 56,
        ))
        .expect("relocation entry size fits");
        assert_eq!(entry_size, 24);
        let entry_count = usize::try_from(file_size).expect("relocation extent fits") / entry_size;
        (0..entry_count)
            .map(|ordinal| file_offset + ordinal * entry_size)
            .find(|entry| read_u64(bytes, *entry) == wanted_offset)
            .expect("fixture relocation entry")
    }

    #[test]
    fn object_relocation_mutations_reject_shape_target_bounds_and_inventory() {
        for relocation_type in [object::elf::R_X86_64_64, object::elf::R_X86_64_PC32] {
            let error = raw_mutated_error(|object| {
                let manifest = mixed_fixture().manifest().clone();
                let entry = relocation_entry_offset(object, &manifest, manifest.relocations()[0]);
                let info = read_u64(object, entry + 8);
                write_u64(
                    object,
                    entry + 8,
                    (info & !u64::from(u32::MAX)) | u64::from(relocation_type),
                );
            });
            assert!(matches!(
                error,
                SafeArtifactLoadError::RawElfRelocation {
                    problem: RawElfRelocationProblem::Type,
                    ..
                }
            ));
        }

        let error = raw_mutated_error(|object| {
            let manifest = mixed_fixture().manifest().clone();
            let entry = relocation_entry_offset(object, &manifest, manifest.relocations()[0]);
            write_u64(object, entry + 16, 0);
        });
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Addend,
                ..
            }
        ));

        let error = raw_mutated_error(|object| {
            let manifest = mixed_fixture().manifest().clone();
            let relocation = manifest.relocations()[0];
            let entry = relocation_entry_offset(object, &manifest, relocation);
            let source = manifest
                .definitions()
                .iter()
                .find(|definition| definition.identity() == relocation.source())
                .expect("source definition");
            let file = object::File::parse(object.as_slice()).expect("fixture parses");
            let name =
                ArtifactFunctionSymbol::new(manifest.artifact(), source.identity()).linker_name();
            let symbol = file.symbol_by_name(&name).expect("source symbol");
            let offset = symbol
                .address()
                .checked_add(source.code_size() - 1)
                .expect("mutated relocation offset fits");
            write_u64(object, entry, offset);
        });
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Bounds,
                ..
            }
        ));

        let error = raw_mutated_error(|object| {
            let manifest = mixed_fixture().manifest().clone();
            let entry = relocation_entry_offset(object, &manifest, manifest.relocations()[0]);
            let file = object::File::parse(object.as_slice()).expect("fixture parses");
            let owner = manifest
                .definitions()
                .iter()
                .find(|definition| !definition.materials().is_empty())
                .expect("fixture material owner");
            let material_name =
                owner.materials()[0].linker_name(manifest.artifact(), owner.identity(), 0);
            let material = file
                .symbol_by_name(&material_name)
                .expect("material symbol");
            let info = read_u64(object, entry + 8);
            let symbol = u64::try_from(material.index().0).expect("symbol index fits");
            write_u64(
                object,
                entry + 8,
                (symbol << 32) | (info & u64::from(u32::MAX)),
            );
        });
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Symbol,
                ..
            }
        ));

        let error = raw_mutated_error(|object| {
            let file = object::File::parse(object.as_slice()).expect("fixture parses");
            let relocation_section = file
                .sections()
                .find(|section| {
                    let header = section_header_offset(object, section.index());
                    read_u32(object, header + 4) == object::elf::SHT_RELA
                })
                .expect("fixture relocation section")
                .index();
            let material = section_index(object, ".rodata");
            let header = section_header_offset(object, relocation_section);
            write_u32(
                object,
                header + 44,
                u32::try_from(material.0).expect("material section index fits u32"),
            );
        });
        assert!(matches!(
            error,
            SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Source,
                ..
            }
        ));

        let (object, manifest) = mixed_fixture().into_parts();
        let manifest = replace_relocations(&object, &manifest, Vec::new());
        let hooks = TestHooks::recording();
        let before = hooks.accounting_snapshot();
        assert!(matches!(
            load_parts_with_hooks(object, manifest, &hooks),
            Err(SafeArtifactLoadError::RawElfRelocation {
                problem: RawElfRelocationProblem::Inventory,
                ..
            })
        ));
        let delta = counter_delta(before, hooks.accounting_snapshot());
        assert_eq!(delta.maps_created, 0);
        assert_eq!(delta.mapped_bytes_created, 0);
        assert_eq!(hooks.page_requests(), 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ProcMap {
        start: usize,
        end: usize,
        permissions: String,
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn proc_maps() -> Vec<ProcMap> {
        std::fs::read_to_string("/proc/self/maps")
            .expect("Linux process maps are readable")
            .lines()
            .map(|line| {
                let mut fields = line.split_whitespace();
                let range = fields.next().expect("map range");
                let permissions = fields.next().expect("map permissions").to_owned();
                let (start, end) = range.split_once('-').expect("map range delimiter");
                ProcMap {
                    start: usize::from_str_radix(start, 16).expect("map start"),
                    end: usize::from_str_radix(end, 16).expect("map end"),
                    permissions,
                }
            })
            .collect()
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn proc_map_at(address: usize) -> Option<ProcMap> {
        proc_maps()
            .into_iter()
            .find(|map| address >= map.start && address < map.end)
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn assert_os_mapping(observation: MappingObservation) {
        let map = proc_map_at(observation.base)
            .unwrap_or_else(|| panic!("{:?} map must be present", observation.kind));
        let expected = match observation.protection {
            ObservedProtection::Writable => "rw-",
            ObservedProtection::ReadOnly => "r--",
            ObservedProtection::Executable => "r-x",
        };
        assert_eq!(
            map.permissions.get(..3),
            Some(expected),
            "{:?} map protection",
            observation.kind
        );
        assert_ne!(map.permissions.get(..3), Some("rwx"));
        let expected_end = observation
            .base
            .checked_add(observation.mapped_bytes)
            .expect("observed map end fits");
        assert!(map.start <= observation.base);
        assert!(map.end >= expected_end);
        assert!(observation.logical_bytes <= observation.mapped_bytes);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn assert_os_observation(observation: LoadObservation) {
        if let Some(text) = observation.text {
            assert_os_mapping(text);
        }
        if let Some(material) = observation.material {
            assert_os_mapping(material);
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum OsFault {
        Stage(LoadStage),
        Allocation(ArtifactMapKind),
        Protection(ArtifactMapKind),
        Pipeline,
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[derive(Debug)]
    struct OsHooks {
        accounting: ArtifactAccountingScope,
        fault: Option<OsFault>,
        alignment_checks: AtomicUsize,
        observations: Mutex<Vec<LoadObservation>>,
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    impl OsHooks {
        fn new(fault: Option<OsFault>) -> Self {
            Self {
                accounting: ArtifactAccountingScope::new(),
                fault,
                alignment_checks: AtomicUsize::new(0),
                observations: Mutex::new(Vec::new()),
            }
        }

        fn observed_mappings(&self) -> BTreeSet<(usize, usize)> {
            self.observations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .flat_map(|observation| [observation.text, observation.material])
                .flatten()
                .map(|mapping| (mapping.base, mapping.mapped_bytes))
                .collect()
        }

        fn assert_all_observed_absent(&self) {
            for (base, _) in self.observed_mappings() {
                assert!(
                    proc_map_at(base).is_none(),
                    "unpublished mapping at {base:#x} must be absent"
                );
            }
        }

        fn accounting_snapshot(&self) -> ArtifactAccountingSnapshot {
            self.accounting.snapshot()
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    impl LoaderHooks for OsHooks {
        fn accounting_scope(&self) -> &ArtifactAccountingScope {
            &self.accounting
        }

        fn target_page_size(&self) -> usize {
            page_size::get()
        }

        fn actual_alignments_validated(
            &self,
            text: MappingObservation,
            material: Option<MappingObservation>,
            sections: &[SectionPlan],
            page_size: usize,
        ) -> Result<(), SafeArtifactLoadError> {
            assert!(text.base.is_multiple_of(page_size));
            if let Some(material) = material {
                assert!(material.base.is_multiple_of(page_size));
            }
            for section in sections {
                let base = match section.map {
                    ArtifactMapKind::Text => text.base,
                    ArtifactMapKind::Material => material.expect("material observation").base,
                };
                let actual = base
                    .checked_add(section.map_offset)
                    .expect("fixture section address fits");
                assert!(actual.is_multiple_of(section.alignment));
                assert_eq!(section.verified_alignment, Some(section.alignment));
            }
            assert_os_mapping(text);
            if let Some(material) = material {
                assert_os_mapping(material);
            }
            self.alignment_checks.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn checkpoint(
            &self,
            stage: LoadStage,
            observation: LoadObservation,
        ) -> Result<(), SafeArtifactLoadError> {
            assert_os_observation(observation);
            self.observations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(observation);
            if self.fault == Some(OsFault::Stage(stage)) {
                return Err(SafeArtifactLoadError::InjectedFailure { stage });
            }
            Ok(())
        }

        fn synchronize_pipeline(&self) -> Result<(), SafeArtifactLoadError> {
            if self.fault == Some(OsFault::Pipeline) {
                return Err(SafeArtifactLoadError::PipelineSynchronization {
                    failure: PipelineSynchronizationFailure::Injected,
                });
            }
            synchronize_production_pipeline()
        }

        fn create_map(
            &self,
            kind: ArtifactMapKind,
            layout: MapLayout,
        ) -> Result<TrackedMap<MmapMut>, SafeArtifactLoadError> {
            if self.fault == Some(OsFault::Allocation(kind)) {
                return Err(SafeArtifactLoadError::MapAllocation {
                    map: kind,
                    source: io::Error::other("injected allocation failure"),
                });
            }
            create_map(&self.accounting, kind, layout)
        }

        fn seal_material(
            &self,
            map: TrackedMap<MmapMut>,
        ) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
            if self.fault == Some(OsFault::Protection(ArtifactMapKind::Material)) {
                return Err(SafeArtifactLoadError::Protection {
                    map: ArtifactMapKind::Material,
                    source: io::Error::other("injected material protection failure"),
                });
            }
            map.seal_read_only()
        }

        fn seal_text(
            &self,
            map: TrackedMap<MmapMut>,
        ) -> Result<TrackedMap<Mmap>, SafeArtifactLoadError> {
            if self.fault == Some(OsFault::Protection(ArtifactMapKind::Text)) {
                return Err(SafeArtifactLoadError::Protection {
                    map: ArtifactMapKind::Text,
                    source: io::Error::other("injected text protection failure"),
                });
            }
            map.seal_read_execute()
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn run_os_mapping_evidence_child() {
        let hooks = OsHooks::new(None);
        let before = hooks.accounting_snapshot();
        let (object, manifest) = mixed_fixture().into_parts();
        let draft = load_parts_with_hooks(object, manifest, &hooks).expect("OS evidence load");
        assert_eq!(hooks.alignment_checks.load(Ordering::Relaxed), 1);
        let text = draft.text.observation(ObservedProtection::Executable);
        let material = draft
            .material
            .as_ref()
            .expect("mixed fixture material")
            .observation(ObservedProtection::ReadOnly);
        assert_os_mapping(text);
        assert_os_mapping(material);

        let first_lease = seal_artifact_draft(draft).expect("OS evidence artifact seals");
        let final_lease = Arc::clone(&first_lease);
        drop(first_lease);
        assert_os_mapping(text);
        assert_os_mapping(material);
        drop(final_lease);
        assert!(proc_map_at(text.base).is_none());
        assert!(proc_map_at(material.base).is_none());
        let success = counter_delta(before, hooks.accounting_snapshot());
        assert_map_terminal_conservation(success, 0, 0);
        assert_eq!(success.final_owner_drops, 1);
        assert_eq!(success.proven_map_drop_completions, 2);
        assert_eq!(success.proven_mapped_bytes_retired, 8_192);

        let fault_stages = [
            vec![
                LoadStage::TextMapCreated,
                LoadStage::MaterialMapCreated,
                LoadStage::ActualAlignmentsValidated,
            ],
            (0..6).map(LoadStage::SectionCopied).collect(),
            (0..3).map(LoadStage::RelocationApplied).collect(),
            vec![
                LoadStage::BeforeMaterialSeal,
                LoadStage::MaterialSealed,
                LoadStage::BeforeTextSeal,
                LoadStage::TextSealed,
                LoadStage::CacheDispositionRecorded,
                LoadStage::PipelineSynchronized,
                LoadStage::ScratchRetired,
                LoadStage::DraftConstructed,
            ],
        ]
        .concat();
        for stage in fault_stages {
            let hooks = OsHooks::new(Some(OsFault::Stage(stage)));
            let (object, manifest) = mixed_fixture().into_parts();
            let before = hooks.accounting_snapshot();
            assert!(matches!(
                load_parts_with_hooks(object, manifest, &hooks),
                Err(SafeArtifactLoadError::InjectedFailure { stage: actual })
                    if actual == stage
            ));
            hooks.assert_all_observed_absent();
            assert_map_terminal_conservation(
                counter_delta(before, hooks.accounting_snapshot()),
                0,
                0,
            );
        }

        for kind in [ArtifactMapKind::Text, ArtifactMapKind::Material] {
            let hooks = OsHooks::new(Some(OsFault::Allocation(kind)));
            let (object, manifest) = mixed_fixture().into_parts();
            let before = hooks.accounting_snapshot();
            assert!(matches!(
                load_parts_with_hooks(object, manifest, &hooks),
                Err(SafeArtifactLoadError::MapAllocation { map, .. }) if map == kind
            ));
            hooks.assert_all_observed_absent();
            assert_map_terminal_conservation(
                counter_delta(before, hooks.accounting_snapshot()),
                0,
                0,
            );
        }
        for kind in [ArtifactMapKind::Material, ArtifactMapKind::Text] {
            let hooks = OsHooks::new(Some(OsFault::Protection(kind)));
            let (object, manifest) = mixed_fixture().into_parts();
            let before = hooks.accounting_snapshot();
            assert!(matches!(
                load_parts_with_hooks(object, manifest, &hooks),
                Err(SafeArtifactLoadError::Protection { map, .. }) if map == kind
            ));
            hooks.assert_all_observed_absent();
            assert_map_terminal_conservation(
                counter_delta(before, hooks.accounting_snapshot()),
                0,
                0,
            );
        }

        let hooks = OsHooks::new(Some(OsFault::Pipeline));
        let (object, manifest) = mixed_fixture().into_parts();
        let before = hooks.accounting_snapshot();
        assert!(matches!(
            load_parts_with_hooks(object, manifest, &hooks),
            Err(SafeArtifactLoadError::PipelineSynchronization {
                failure: PipelineSynchronizationFailure::Injected,
            })
        ));
        hooks.assert_all_observed_absent();
        assert_map_terminal_conservation(counter_delta(before, hooks.accounting_snapshot()), 0, 0);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn safe_loader_os_mapping_evidence() {
        const CHILD_ENV: &str = "DREAM_SAFE_ARTIFACT_LOADER_OS_CHILD";
        if std::env::var_os(CHILD_ENV).is_some() {
            run_os_mapping_evidence_child();
            return;
        }

        let executable = std::env::current_exe().expect("current unit-test executable");
        let output = std::process::Command::new(executable)
            .arg("--exact")
            .arg("safe_artifact_loader::tests::safe_loader_os_mapping_evidence")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(CHILD_ENV, "1")
            .output()
            .expect("isolated loader evidence child starts");
        assert!(
            output.status.success(),
            "isolated loader evidence failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn manifest_decoder_rejects_the_previous_integer_layout() {
        use dreamvm_native_code::{ArtifactManifestDecodeLimits, ArtifactManifestError};

        // This small manifest records the previous integer layout.
        // Its schema is rejected before the object bytes are needed.
        let error = ArtifactManifest::decode(
            include_bytes!("../tests/fixtures/integer-v4-code-prefix32.manifest"),
            ArtifactManifestDecodeLimits::default(),
        )
        .expect_err("the previous schema is not admitted by the current decoder");
        assert!(matches!(error, ArtifactManifestError::IntegerProductGraph));
    }
}
