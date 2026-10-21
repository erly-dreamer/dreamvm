//! Backend-neutral value schema for one sealed native text artifact.

use std::fmt;
use std::mem::size_of;

use sha2::{Digest as _, Sha256};

use crate::{
    ArtifactAbiRequirements, ArtifactEntryOrdinal, ArtifactKeyDigest, ArtifactManifest,
    ArtifactMaterialKind, ArtifactObjectIdentity, ArtifactRelocation, ArtifactRelocationEncoding,
    ArtifactRelocationKind, NativeExecutionProduct, NativeFunctionIdentity, TargetSpec,
};

/// Dense ordinal of one admitted allocated section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextArtifactSectionOrdinal(u32);

impl TextArtifactSectionOrdinal {
    /// Construct an ordinal supplied by a closed-object loader.
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// Return the zero-based ordinal.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Dense ordinal of one manifest definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextArtifactDefinitionOrdinal(u32);

impl TextArtifactDefinitionOrdinal {
    /// Construct an ordinal supplied by a closed-object loader.
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// Return the zero-based ordinal.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Dense ordinal of one manifest relocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextArtifactRelocationOrdinal(u32);

impl TextArtifactRelocationOrdinal {
    /// Construct an ordinal supplied by a closed-object loader.
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// Return the zero-based ordinal.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Independently protected mapping family owned by a sealed artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextArtifactMapKind {
    /// Executable machine text.
    Text,
    /// Read-only semantic material.
    Material,
}

/// Final protection of one immutable mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactMapProtection {
    /// Readable and executable, but not writable.
    ReadExecute,
    /// Readable, but neither writable nor executable.
    ReadOnly,
}

/// Target instruction-cache contract completed before sealing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactCacheDisposition {
    /// Coherent x86_64 instruction and data caches need no range flush.
    CoherentX86_64,
}

/// Process instruction-pipeline synchronization completed before sealing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactPipelineDisposition {
    /// The process-wide synchronization primitive completed successfully.
    ProcessWideSynchronized,
}

/// Source-map ownership selected by the native execution product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactSourceMapDisposition {
    /// This product owns no source-map payload.
    AbsentForProduct,
}

/// Platform-unwind ownership selected by the native execution product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactPlatformUnwindDisposition {
    /// This product neither owns nor registers a platform unwind table.
    NotRegisteredForProduct,
}

/// Requested or physical cost that the safe loader cannot attribute exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextArtifactUnavailableCost {
    /// Resident-set contribution is unavailable.
    ResidentSet,
    /// Page-table contribution is unavailable.
    PageTables,
    /// Allocator metadata contribution is unavailable.
    AllocatorMetadata,
    /// Kernel mapping metadata contribution is unavailable.
    KernelMetadata,
    /// Opaque parser and owned manifest-container allocations are unavailable.
    ParserContainerAllocations,
    /// Encoder and collection spare capacity during sealing is unavailable.
    SealContainerCapacity,
    /// Reference-count allocation headers are unavailable.
    ReferenceCountHeader,
    /// Shared observer-scope allocation attribution is unavailable.
    SharedObserverAllocation,
}

/// Complete canonical unavailable-cost inventory.
pub const TEXT_ARTIFACT_UNAVAILABLE_COSTS: [TextArtifactUnavailableCost; 8] = [
    TextArtifactUnavailableCost::ResidentSet,
    TextArtifactUnavailableCost::PageTables,
    TextArtifactUnavailableCost::AllocatorMetadata,
    TextArtifactUnavailableCost::KernelMetadata,
    TextArtifactUnavailableCost::ParserContainerAllocations,
    TextArtifactUnavailableCost::SealContainerCapacity,
    TextArtifactUnavailableCost::ReferenceCountHeader,
    TextArtifactUnavailableCost::SharedObserverAllocation,
];

/// Exact requested and mapped extents for one physical mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactMapLedger {
    kind: TextArtifactMapKind,
    content_bytes: u64,
    logical_bytes: u64,
    mapped_bytes: u64,
    internal_padding_bytes: u64,
    tail_padding_bytes: u64,
    section_count: u32,
    protection: TextArtifactMapProtection,
}

impl TextArtifactMapLedger {
    /// Construct one declared map ledger. The descriptor checks its equations.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        kind: TextArtifactMapKind,
        content_bytes: u64,
        logical_bytes: u64,
        mapped_bytes: u64,
        internal_padding_bytes: u64,
        tail_padding_bytes: u64,
        section_count: u32,
        protection: TextArtifactMapProtection,
    ) -> Self {
        Self {
            kind,
            content_bytes,
            logical_bytes,
            mapped_bytes,
            internal_padding_bytes,
            tail_padding_bytes,
            section_count,
            protection,
        }
    }

    /// Mapping family.
    pub const fn kind(self) -> TextArtifactMapKind {
        self.kind
    }

    /// Sum of section payload bytes.
    pub const fn content_bytes(self) -> u64 {
        self.content_bytes
    }

    /// Payload plus internal alignment padding requested from the mapper.
    pub const fn logical_bytes(self) -> u64 {
        self.logical_bytes
    }

    /// Page-rounded physical mapping extent.
    pub const fn mapped_bytes(self) -> u64 {
        self.mapped_bytes
    }

    /// Alignment gaps between sections.
    pub const fn internal_padding_bytes(self) -> u64 {
        self.internal_padding_bytes
    }

    /// Page-rounding gap after the logical extent.
    pub const fn tail_padding_bytes(self) -> u64 {
        self.tail_padding_bytes
    }

    /// Number of sections placed in this mapping.
    pub const fn section_count(self) -> u32 {
        self.section_count
    }

    /// Final mapping protection.
    pub const fn protection(self) -> TextArtifactMapProtection {
        self.protection
    }
}

/// Exact placement and alignment of one source object section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactSection {
    ordinal: TextArtifactSectionOrdinal,
    source_section: u32,
    map: TextArtifactMapKind,
    map_offset: u64,
    content_bytes: u64,
    requested_alignment: u64,
    verified_alignment: u64,
}

impl TextArtifactSection {
    /// Construct a section placement supplied by a closed-object loader.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        ordinal: TextArtifactSectionOrdinal,
        source_section: u32,
        map: TextArtifactMapKind,
        map_offset: u64,
        content_bytes: u64,
        requested_alignment: u64,
        verified_alignment: u64,
    ) -> Self {
        Self {
            ordinal,
            source_section,
            map,
            map_offset,
            content_bytes,
            requested_alignment,
            verified_alignment,
        }
    }

    /// Dense section ordinal in source-section order.
    pub const fn ordinal(self) -> TextArtifactSectionOrdinal {
        self.ordinal
    }

    /// Original object-file section index.
    pub const fn source_section(self) -> u32 {
        self.source_section
    }

    /// Mapping family containing the section.
    pub const fn map(self) -> TextArtifactMapKind {
        self.map
    }

    /// Mapping-relative start of the section.
    pub const fn map_offset(self) -> u64 {
        self.map_offset
    }

    /// Exact section payload extent.
    pub const fn content_bytes(self) -> u64 {
        self.content_bytes
    }

    /// Alignment declared by the source section.
    pub const fn requested_alignment(self) -> u64 {
        self.requested_alignment
    }

    /// Alignment proven against the actual mapping base.
    pub const fn verified_alignment(self) -> u64 {
        self.verified_alignment
    }
}

/// Exact placement of one manifest definition in the text mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactDefinition {
    ordinal: TextArtifactDefinitionOrdinal,
    identity: NativeFunctionIdentity,
    entry_ordinal: Option<ArtifactEntryOrdinal>,
    source_section: u32,
    section_relative_offset: u64,
    text_offset: u64,
    code_size: u64,
}

impl TextArtifactDefinition {
    /// Construct a definition placement supplied by a closed-object loader.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        ordinal: TextArtifactDefinitionOrdinal,
        identity: NativeFunctionIdentity,
        entry_ordinal: Option<ArtifactEntryOrdinal>,
        source_section: u32,
        section_relative_offset: u64,
        text_offset: u64,
        code_size: u64,
    ) -> Self {
        Self {
            ordinal,
            identity,
            entry_ordinal,
            source_section,
            section_relative_offset,
            text_offset,
            code_size,
        }
    }

    /// Dense ordinal in canonical manifest-definition order.
    pub const fn ordinal(self) -> TextArtifactDefinitionOrdinal {
        self.ordinal
    }

    /// Stable definition and role identity.
    pub const fn identity(self) -> NativeFunctionIdentity {
        self.identity
    }

    /// Dense static-catalog ordinal when this definition is callable.
    pub const fn entry_ordinal(self) -> Option<ArtifactEntryOrdinal> {
        self.entry_ordinal
    }

    /// Original object-file text section index.
    pub const fn source_section(self) -> u32 {
        self.source_section
    }

    /// Byte offset from the start of the source section.
    pub const fn section_relative_offset(self) -> u64 {
        self.section_relative_offset
    }

    /// Byte offset from the start of the text mapping.
    pub const fn text_offset(self) -> u64 {
        self.text_offset
    }

    /// Exact definition extent authenticated by the manifest.
    pub const fn code_size(self) -> u64 {
        self.code_size
    }
}

/// Exact placement of one manifest material payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactMaterial {
    definition: TextArtifactDefinitionOrdinal,
    ordinal: u32,
    kind: ArtifactMaterialKind,
    source_section: u32,
    section_relative_offset: u64,
    material_offset: u64,
    byte_len: u64,
}

impl TextArtifactMaterial {
    /// Construct a material placement supplied by a closed-object loader.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        definition: TextArtifactDefinitionOrdinal,
        ordinal: u32,
        kind: ArtifactMaterialKind,
        source_section: u32,
        section_relative_offset: u64,
        material_offset: u64,
        byte_len: u64,
    ) -> Self {
        Self {
            definition,
            ordinal,
            kind,
            source_section,
            section_relative_offset,
            material_offset,
            byte_len,
        }
    }

    /// Dense owning-definition ordinal.
    pub const fn definition(self) -> TextArtifactDefinitionOrdinal {
        self.definition
    }

    /// Dense material ordinal within the owning definition.
    pub const fn ordinal(self) -> u32 {
        self.ordinal
    }

    /// Canonical semantic-material family.
    pub const fn kind(self) -> ArtifactMaterialKind {
        self.kind
    }

    /// Original object-file material section index.
    pub const fn source_section(self) -> u32 {
        self.source_section
    }

    /// Byte offset from the start of the source section.
    pub const fn section_relative_offset(self) -> u64 {
        self.section_relative_offset
    }

    /// Byte offset from the start of the material mapping.
    pub const fn material_offset(self) -> u64 {
        self.material_offset
    }

    /// Exact authenticated material extent.
    pub const fn byte_len(self) -> u64 {
        self.byte_len
    }
}

/// Exact closed relocation edge and the bytes retained in executable text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactRelocation {
    ordinal: TextArtifactRelocationOrdinal,
    relocation: ArtifactRelocation,
    source_definition: TextArtifactDefinitionOrdinal,
    target_definition: TextArtifactDefinitionOrdinal,
    source_section: u32,
    section_relative_offset: u64,
    text_offset: u64,
    patched_bytes: [u8; 4],
}

impl TextArtifactRelocation {
    /// Construct a relocation placement supplied by a closed-object loader.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        ordinal: TextArtifactRelocationOrdinal,
        relocation: ArtifactRelocation,
        source_definition: TextArtifactDefinitionOrdinal,
        target_definition: TextArtifactDefinitionOrdinal,
        source_section: u32,
        section_relative_offset: u64,
        text_offset: u64,
        patched_bytes: [u8; 4],
    ) -> Self {
        Self {
            ordinal,
            relocation,
            source_definition,
            target_definition,
            source_section,
            section_relative_offset,
            text_offset,
            patched_bytes,
        }
    }

    /// Dense ordinal in canonical manifest-relocation order.
    pub const fn ordinal(self) -> TextArtifactRelocationOrdinal {
        self.ordinal
    }

    /// Canonical manifest relocation record.
    pub const fn relocation(self) -> ArtifactRelocation {
        self.relocation
    }

    /// Dense source-definition ordinal.
    pub const fn source_definition(self) -> TextArtifactDefinitionOrdinal {
        self.source_definition
    }

    /// Dense target-definition ordinal in this same artifact.
    pub const fn target_definition(self) -> TextArtifactDefinitionOrdinal {
        self.target_definition
    }

    /// Original object-file source section index.
    pub const fn source_section(self) -> u32 {
        self.source_section
    }

    /// Relocation field offset from the start of the source section.
    pub const fn section_relative_offset(self) -> u64 {
        self.section_relative_offset
    }

    /// Relocation field offset from the start of the text mapping.
    pub const fn text_offset(self) -> u64 {
        self.text_offset
    }

    /// Actual four bytes revalidated in the sealed text mapping.
    pub const fn patched_bytes(self) -> [u8; 4] {
        self.patched_bytes
    }
}

/// Exact retained, transient, and unavailable memory attribution.
#[derive(Debug, PartialEq, Eq)]
pub struct TextArtifactLedger {
    target_page_size: u64,
    text: TextArtifactMapLedger,
    material: Option<TextArtifactMapLedger>,
    logical_bytes: u64,
    mapped_bytes: u64,
    padding_bytes: u64,
    canonical_descriptor_bytes: u64,
    canonical_key_bytes: u64,
    section_inventory_bytes: u64,
    definition_inventory_bytes: u64,
    material_inventory_bytes: u64,
    relocation_inventory_bytes: u64,
    schema_owner_bytes: u64,
    concrete_owner_bytes: u64,
    retained_schema_bytes: u64,
    retained_heap_bytes: u64,
    retained_requested_bytes: u64,
    source_map: TextArtifactSourceMapDisposition,
    source_map_bytes: u64,
    material_bytes: u64,
    relocation_bytes: u64,
    temporary_object_bytes: u64,
    build_scratch_peak_bytes: u64,
    seal_scratch_peak_bytes: u64,
    transient_peak_bytes: u64,
    cache: TextArtifactCacheDisposition,
    pipeline: TextArtifactPipelineDisposition,
    platform_unwind: TextArtifactPlatformUnwindDisposition,
    platform_unwind_bytes: u64,
    unavailable_costs: [TextArtifactUnavailableCost; TEXT_ARTIFACT_UNAVAILABLE_COSTS.len()],
}

impl TextArtifactLedger {
    /// Construct exact ledger inputs. The descriptor validates every equation.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        target_page_size: u64,
        text: TextArtifactMapLedger,
        material: Option<TextArtifactMapLedger>,
        logical_bytes: u64,
        mapped_bytes: u64,
        padding_bytes: u64,
        canonical_descriptor_bytes: u64,
        canonical_key_bytes: u64,
        section_inventory_bytes: u64,
        definition_inventory_bytes: u64,
        material_inventory_bytes: u64,
        relocation_inventory_bytes: u64,
        schema_owner_bytes: u64,
        concrete_owner_bytes: u64,
        retained_schema_bytes: u64,
        retained_heap_bytes: u64,
        retained_requested_bytes: u64,
        source_map: TextArtifactSourceMapDisposition,
        source_map_bytes: u64,
        material_bytes: u64,
        relocation_bytes: u64,
        temporary_object_bytes: u64,
        build_scratch_peak_bytes: u64,
        seal_scratch_peak_bytes: u64,
        transient_peak_bytes: u64,
        cache: TextArtifactCacheDisposition,
        pipeline: TextArtifactPipelineDisposition,
        platform_unwind: TextArtifactPlatformUnwindDisposition,
        platform_unwind_bytes: u64,
        unavailable_costs: [TextArtifactUnavailableCost; TEXT_ARTIFACT_UNAVAILABLE_COSTS.len()],
    ) -> Self {
        Self {
            target_page_size,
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
            source_map,
            source_map_bytes,
            material_bytes,
            relocation_bytes,
            temporary_object_bytes,
            build_scratch_peak_bytes,
            seal_scratch_peak_bytes,
            transient_peak_bytes,
            cache,
            pipeline,
            platform_unwind,
            platform_unwind_bytes,
            unavailable_costs,
        }
    }

    /// Target page size used for both anonymous maps.
    pub const fn target_page_size(&self) -> u64 {
        self.target_page_size
    }

    /// Executable text mapping ledger.
    pub const fn text(&self) -> TextArtifactMapLedger {
        self.text
    }

    /// Read-only material mapping ledger, when material exists.
    pub const fn material(&self) -> Option<TextArtifactMapLedger> {
        self.material
    }

    /// Sum of aligned logical extents across all owned mappings.
    pub const fn logical_bytes(&self) -> u64 {
        self.logical_bytes
    }

    /// Sum of page-rounded extents across all owned mappings.
    pub const fn mapped_bytes(&self) -> u64 {
        self.mapped_bytes
    }

    /// Sum of internal and tail padding across all owned mappings.
    pub const fn padding_bytes(&self) -> u64 {
        self.padding_bytes
    }

    /// Exact canonical manifest payload retained by the descriptor.
    pub const fn canonical_descriptor_bytes(&self) -> u64 {
        self.canonical_descriptor_bytes
    }

    /// Exact separately boxed canonical key payload.
    pub const fn canonical_key_bytes(&self) -> u64 {
        self.canonical_key_bytes
    }

    /// Requested payload bytes for the retained section inventory.
    pub const fn section_inventory_bytes(&self) -> u64 {
        self.section_inventory_bytes
    }

    /// Requested payload bytes for the retained definition inventory.
    pub const fn definition_inventory_bytes(&self) -> u64 {
        self.definition_inventory_bytes
    }

    /// Requested payload bytes for the retained material inventory.
    pub const fn material_inventory_bytes(&self) -> u64 {
        self.material_inventory_bytes
    }

    /// Requested payload bytes for the retained relocation inventory.
    pub const fn relocation_inventory_bytes(&self) -> u64 {
        self.relocation_inventory_bytes
    }

    /// Inline bytes of the backend-neutral descriptor value.
    pub const fn schema_owner_bytes(&self) -> u64 {
        self.schema_owner_bytes
    }

    /// Inline private physical-owner bytes excluding the embedded descriptor.
    pub const fn concrete_owner_bytes(&self) -> u64 {
        self.concrete_owner_bytes
    }

    /// Inventories plus the inline backend-neutral descriptor value.
    pub const fn retained_schema_bytes(&self) -> u64 {
        self.retained_schema_bytes
    }

    /// All exact retained allocator-requested payload outside the maps.
    pub const fn retained_heap_bytes(&self) -> u64 {
        self.retained_heap_bytes
    }

    /// Mapped pages plus all exact retained heap payload.
    pub const fn retained_requested_bytes(&self) -> u64 {
        self.retained_requested_bytes
    }

    /// Typed source-map disposition.
    pub const fn source_map(&self) -> TextArtifactSourceMapDisposition {
        self.source_map
    }

    /// Exact retained source-map payload extent.
    pub const fn source_map_bytes(&self) -> u64 {
        self.source_map_bytes
    }

    /// Exact semantic-material payload extent.
    pub const fn material_bytes(&self) -> u64 {
        self.material_bytes
    }

    /// Sum of distinct relocation field widths.
    pub const fn relocation_bytes(&self) -> u64 {
        self.relocation_bytes
    }

    /// Temporary object bytes retired before descriptor construction.
    pub const fn temporary_object_bytes(&self) -> u64 {
        self.temporary_object_bytes
    }

    /// Peak build-only layout and validation scratch.
    pub const fn build_scratch_peak_bytes(&self) -> u64 {
        self.build_scratch_peak_bytes
    }

    /// Peak exact seal-only scratch while the immutable draft facts are live.
    pub const fn seal_scratch_peak_bytes(&self) -> u64 {
        self.seal_scratch_peak_bytes
    }

    /// Larger of the non-overlapping build and seal temporary-byte peaks.
    pub const fn transient_peak_bytes(&self) -> u64 {
        self.transient_peak_bytes
    }

    /// Target cache disposition completed before the seal.
    pub const fn cache(&self) -> TextArtifactCacheDisposition {
        self.cache
    }

    /// Process pipeline disposition completed before the seal.
    pub const fn pipeline(&self) -> TextArtifactPipelineDisposition {
        self.pipeline
    }

    /// Typed platform-unwind disposition.
    pub const fn platform_unwind(&self) -> TextArtifactPlatformUnwindDisposition {
        self.platform_unwind
    }

    /// Exact retained platform-unwind payload extent.
    pub const fn platform_unwind_bytes(&self) -> u64 {
        self.platform_unwind_bytes
    }

    /// Complete requested or physical costs that remain unavailable.
    pub const fn unavailable_costs(
        &self,
    ) -> &[TextArtifactUnavailableCost; TEXT_ARTIFACT_UNAVAILABLE_COSTS.len()] {
        &self.unavailable_costs
    }
}

/// Prepared canonical inputs for one text-artifact descriptor.
///
/// The fields are private so the canonical manifest and its separately
/// retained key cannot be mixed. This is a construction input, not runtime
/// authority.
#[doc(hidden)]
#[derive(Debug)]
pub struct TextArtifactDescriptorInput {
    manifest: ArtifactManifest,
    canonical_manifest: Box<[u8]>,
    canonical_key: Box<[u8]>,
}

impl TextArtifactDescriptorInput {
    /// Canonically encode a validated manifest and its exact key once each.
    pub fn from_manifest(manifest: ArtifactManifest) -> Self {
        let canonical_key = manifest.key().canonical_bytes().into_boxed_slice();
        let canonical_manifest = manifest
            .canonical_bytes_with_key(&canonical_key)
            .into_boxed_slice();
        Self {
            manifest,
            canonical_manifest,
            canonical_key,
        }
    }

    /// Exact canonical manifest payload length.
    pub fn canonical_manifest_len(&self) -> usize {
        self.canonical_manifest.len()
    }

    /// Exact canonical key payload length.
    pub fn canonical_key_len(&self) -> usize {
        self.canonical_key.len()
    }

    /// Validated manifest used to derive both canonical payloads.
    #[doc(hidden)]
    pub const fn manifest(&self) -> &ArtifactManifest {
        &self.manifest
    }
}

/// Canonical, pointer-free declared ledger for one text artifact.
///
/// Its fields are arithmetically validated declarations. The value owns no map
/// and therefore cannot prove that any physical map exists, has the declared
/// extent, contains the declared bytes, or has the declared protection. A
/// backend must join it to private immutable maps before the resulting concrete
/// artifact is runtime authority. This value contains no address, pointer,
/// executable view, mapping handle, observer identity, or VM identity.
///
/// ```compile_fail
/// use dreamvm_native_code::TextArtifactDescriptor;
/// fn raw_address(descriptor: &TextArtifactDescriptor) -> *const u8 {
///     descriptor.as_ptr()
/// }
/// ```
///
/// ```compile_fail
/// use dreamvm_native_code::TextArtifactDescriptor;
/// fn executable_view(descriptor: &TextArtifactDescriptor) -> &'static [u8] {
///     descriptor.executable_bytes()
/// }
/// ```
///
/// ```compile_fail
/// use dreamvm_native_code::TextArtifactDescriptor;
/// fn byte_ref(descriptor: &TextArtifactDescriptor) -> &[u8] {
///     descriptor.as_ref()
/// }
/// ```
///
/// ```compile_fail
/// use dreamvm_native_code::TextArtifactDescriptor;
/// fn entry(descriptor: &TextArtifactDescriptor) {
///     let _function_pointer = descriptor.entry();
/// }
/// ```
///
/// ```compile_fail
/// use dreamvm_native_code::TextArtifactDescriptor;
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<TextArtifactDescriptor>();
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct TextArtifactDescriptor {
    canonical_manifest: Box<[u8]>,
    canonical_key: Box<[u8]>,
    artifact: ArtifactKeyDigest,
    object: ArtifactObjectIdentity,
    abi: ArtifactAbiRequirements,
    product: NativeExecutionProduct,
    ledger: TextArtifactLedger,
    sections: Box<[TextArtifactSection]>,
    definitions: Box<[TextArtifactDefinition]>,
    materials: Box<[TextArtifactMaterial]>,
    relocations: Box<[TextArtifactRelocation]>,
}

impl TextArtifactDescriptor {
    /// Validate one complete backend-neutral declared artifact graph.
    ///
    /// The prepared input's canonical manifest and key are retained verbatim.
    /// Every inventory must be dense, closed, and agree with that manifest.
    ///
    /// # Errors
    ///
    /// Returns a typed error for a malformed manifest, unsupported product,
    /// incomplete inventory, inconsistent placement, failed ledger equation,
    /// or checked arithmetic overflow.
    pub fn try_new(
        input: TextArtifactDescriptorInput,
        ledger: TextArtifactLedger,
        sections: Box<[TextArtifactSection]>,
        definitions: Box<[TextArtifactDefinition]>,
        materials: Box<[TextArtifactMaterial]>,
        relocations: Box<[TextArtifactRelocation]>,
    ) -> Result<Self, TextArtifactDescriptorError> {
        let TextArtifactDescriptorInput {
            manifest,
            canonical_manifest,
            canonical_key,
        } = input;
        let product = manifest.key().dimensions().product;
        match product {
            NativeExecutionProduct::ScopedTermControlAbi30 => {
                manifest
                    .key()
                    .scoped_term_control_fingerprints()
                    .map_err(|_| TextArtifactDescriptorError::UnsupportedProduct(product))?;
            }
            NativeExecutionProduct::LegacyOwningAbi12 => {}
            NativeExecutionProduct::ExecutionWordIntegerAbi20 => {
                manifest
                    .key()
                    .execution_word_integer_fingerprints()
                    .map_err(|_| TextArtifactDescriptorError::UnsupportedProduct(product))?;
            }
            #[cfg(feature = "integer-machine-child-jit")]
            NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21 => {
                manifest
                    .key()
                    .execution_word_integer_fingerprints()
                    .map_err(|_| TextArtifactDescriptorError::UnsupportedProduct(product))?;
            }
            NativeExecutionProduct::PreparedBifEffectLoopAbi21 => {
                manifest
                    .key()
                    .prepared_bif_effect_loop_fingerprints()
                    .map_err(|_| TextArtifactDescriptorError::UnsupportedProduct(product))?;
            }
        }
        if manifest.key().dimensions().target != TargetSpec::baseline_x86_64_linux() {
            return Err(TextArtifactDescriptorError::UnsupportedTarget);
        }
        let artifact = ArtifactKeyDigest::new(Sha256::digest(&canonical_key).into());

        validate_ledger(
            &ledger,
            &canonical_manifest,
            &canonical_key,
            &sections,
            &definitions,
            &materials,
            &relocations,
            &manifest,
        )?;
        validate_sections(&ledger, &sections)?;
        validate_definitions(&manifest, &sections, &definitions)?;
        validate_materials(&manifest, &ledger, &sections, &definitions, &materials)?;
        validate_relocations(&manifest, &ledger, &sections, &definitions, &relocations)?;

        Ok(Self {
            canonical_manifest,
            canonical_key,
            artifact,
            object: manifest.object(),
            abi: manifest.abi(),
            product,
            ledger,
            sections,
            definitions,
            materials,
            relocations,
        })
    }

    /// Canonical manifest bytes retained as the exact descriptor payload.
    pub fn canonical_manifest(&self) -> &[u8] {
        &self.canonical_manifest
    }

    /// Canonical persistent-key bytes retained without an opaque key clone.
    pub fn canonical_key(&self) -> &[u8] {
        &self.canonical_key
    }

    /// Digest of the complete persistent artifact key.
    pub const fn artifact(&self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Exact finished-object identity bound by the manifest.
    pub const fn object(&self) -> ArtifactObjectIdentity {
        self.object
    }

    /// Runtime ABI requirements authenticated by the canonical manifest.
    pub const fn abi(&self) -> ArtifactAbiRequirements {
        self.abi
    }

    /// Exact native execution product.
    pub const fn product(&self) -> NativeExecutionProduct {
        self.product
    }

    /// Exact retained, transient, and unavailable cost ledger.
    pub const fn ledger(&self) -> &TextArtifactLedger {
        &self.ledger
    }

    /// Dense admitted section inventory.
    pub fn sections(&self) -> &[TextArtifactSection] {
        &self.sections
    }

    /// Dense canonical definition and role inventory.
    pub fn definitions(&self) -> &[TextArtifactDefinition] {
        &self.definitions
    }

    /// Dense semantic-material placement inventory.
    pub fn materials(&self) -> &[TextArtifactMaterial] {
        &self.materials
    }

    /// Dense closed same-artifact relocation inventory.
    pub fn relocations(&self) -> &[TextArtifactRelocation] {
        &self.relocations
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_ledger(
    ledger: &TextArtifactLedger,
    canonical_manifest: &[u8],
    canonical_key: &[u8],
    sections: &[TextArtifactSection],
    definitions: &[TextArtifactDefinition],
    materials: &[TextArtifactMaterial],
    relocations: &[TextArtifactRelocation],
    manifest: &ArtifactManifest,
) -> Result<(), TextArtifactDescriptorError> {
    if ledger.target_page_size == 0 || !ledger.target_page_size.is_power_of_two() {
        return Err(TextArtifactDescriptorError::TargetPageSize);
    }
    validate_map(
        ledger.text,
        ledger.target_page_size,
        TextArtifactMapKind::Text,
    )?;
    if let Some(material) = ledger.material {
        validate_map(
            material,
            ledger.target_page_size,
            TextArtifactMapKind::Material,
        )?;
    }
    let material_logical = ledger
        .material
        .map_or(0, TextArtifactMapLedger::logical_bytes);
    let material_mapped = ledger
        .material
        .map_or(0, TextArtifactMapLedger::mapped_bytes);
    let material_padding = match ledger.material {
        Some(map) => map
            .internal_padding_bytes
            .checked_add(map.tail_padding_bytes)
            .ok_or(TextArtifactDescriptorError::Overflow(
                "material padding bytes",
            ))?,
        None => 0,
    };
    let logical_bytes = ledger
        .text
        .logical_bytes
        .checked_add(material_logical)
        .ok_or(TextArtifactDescriptorError::Overflow("total logical bytes"))?;
    let mapped_bytes = ledger
        .text
        .mapped_bytes
        .checked_add(material_mapped)
        .ok_or(TextArtifactDescriptorError::Overflow("total mapped bytes"))?;
    let text_padding = ledger
        .text
        .internal_padding_bytes
        .checked_add(ledger.text.tail_padding_bytes)
        .ok_or(TextArtifactDescriptorError::Overflow("text padding bytes"))?;
    let padding_bytes = text_padding
        .checked_add(material_padding)
        .ok_or(TextArtifactDescriptorError::Overflow("total padding bytes"))?;
    if ledger.logical_bytes != logical_bytes
        || ledger.mapped_bytes != mapped_bytes
        || ledger.padding_bytes != padding_bytes
    {
        return Err(TextArtifactDescriptorError::AggregateMapBytes);
    }
    if ledger.source_map != TextArtifactSourceMapDisposition::AbsentForProduct
        || ledger.source_map_bytes != 0
    {
        return Err(TextArtifactDescriptorError::SourceMapDisposition);
    }
    if ledger.platform_unwind != TextArtifactPlatformUnwindDisposition::NotRegisteredForProduct
        || ledger.platform_unwind_bytes != 0
    {
        return Err(TextArtifactDescriptorError::PlatformUnwindDisposition);
    }
    if ledger.unavailable_costs != TEXT_ARTIFACT_UNAVAILABLE_COSTS {
        return Err(TextArtifactDescriptorError::UnavailableCosts);
    }
    let descriptor_bytes = slice_payload_bytes(canonical_manifest, "canonical descriptor bytes")?;
    let key_bytes = slice_payload_bytes(canonical_key, "canonical key bytes")?;
    if ledger.canonical_descriptor_bytes != descriptor_bytes {
        return Err(TextArtifactDescriptorError::DescriptorBytes);
    }
    if ledger.canonical_key_bytes != key_bytes {
        return Err(TextArtifactDescriptorError::CanonicalKeyBytes);
    }
    let expected_inventory_bytes = [
        (
            ledger.section_inventory_bytes,
            inventory_payload_bytes::<TextArtifactSection>(sections.len(), "section inventory")?,
        ),
        (
            ledger.definition_inventory_bytes,
            inventory_payload_bytes::<TextArtifactDefinition>(
                definitions.len(),
                "definition inventory",
            )?,
        ),
        (
            ledger.material_inventory_bytes,
            inventory_payload_bytes::<TextArtifactMaterial>(materials.len(), "material inventory")?,
        ),
        (
            ledger.relocation_inventory_bytes,
            inventory_payload_bytes::<TextArtifactRelocation>(
                relocations.len(),
                "relocation inventory",
            )?,
        ),
    ];
    if expected_inventory_bytes
        .iter()
        .any(|(actual, expected)| actual != expected)
    {
        return Err(TextArtifactDescriptorError::InventoryBytes);
    }
    let schema_owner_bytes = u64::try_from(size_of::<TextArtifactDescriptor>())
        .map_err(|_| TextArtifactDescriptorError::Overflow("schema owner bytes"))?;
    if ledger.schema_owner_bytes != schema_owner_bytes {
        return Err(TextArtifactDescriptorError::SchemaOwnerBytes);
    }
    let inventory_bytes = expected_inventory_bytes
        .iter()
        .try_fold(0_u64, |total, (_, bytes)| total.checked_add(*bytes))
        .ok_or(TextArtifactDescriptorError::Overflow("inventory bytes"))?;
    let retained_schema_bytes = schema_owner_bytes.checked_add(inventory_bytes).ok_or(
        TextArtifactDescriptorError::Overflow("retained schema bytes"),
    )?;
    let retained_heap_bytes = descriptor_bytes
        .checked_add(key_bytes)
        .and_then(|total| total.checked_add(retained_schema_bytes))
        .and_then(|total| total.checked_add(ledger.concrete_owner_bytes))
        .and_then(|total| total.checked_add(ledger.source_map_bytes))
        .and_then(|total| total.checked_add(ledger.platform_unwind_bytes))
        .ok_or(TextArtifactDescriptorError::Overflow("retained heap bytes"))?;
    let retained_requested_bytes = ledger.mapped_bytes.checked_add(retained_heap_bytes).ok_or(
        TextArtifactDescriptorError::Overflow("retained requested bytes"),
    )?;
    if ledger.retained_schema_bytes != retained_schema_bytes
        || ledger.retained_heap_bytes != retained_heap_bytes
        || ledger.retained_requested_bytes != retained_requested_bytes
    {
        return Err(TextArtifactDescriptorError::RetainedBytes);
    }
    if ledger.temporary_object_bytes != manifest.object().byte_len() {
        return Err(TextArtifactDescriptorError::TransientBytes);
    }
    let build_phase_peak = ledger
        .temporary_object_bytes
        .checked_add(ledger.build_scratch_peak_bytes)
        .ok_or(TextArtifactDescriptorError::Overflow(
            "build phase peak bytes",
        ))?;
    let transient_peak_bytes = build_phase_peak.max(ledger.seal_scratch_peak_bytes);
    if ledger.transient_peak_bytes != transient_peak_bytes {
        return Err(TextArtifactDescriptorError::TransientBytes);
    }
    let expected_material_bytes = ledger
        .material
        .map_or(0, TextArtifactMapLedger::content_bytes);
    if ledger.material_bytes != expected_material_bytes {
        return Err(TextArtifactDescriptorError::MaterialBytes);
    }
    Ok(())
}

fn slice_payload_bytes(
    bytes: &[u8],
    what: &'static str,
) -> Result<u64, TextArtifactDescriptorError> {
    u64::try_from(bytes.len()).map_err(|_| TextArtifactDescriptorError::Overflow(what))
}

fn inventory_payload_bytes<T>(
    len: usize,
    what: &'static str,
) -> Result<u64, TextArtifactDescriptorError> {
    let bytes = len
        .checked_mul(size_of::<T>())
        .ok_or(TextArtifactDescriptorError::Overflow(what))?;
    u64::try_from(bytes).map_err(|_| TextArtifactDescriptorError::Overflow(what))
}

fn validate_map(
    map: TextArtifactMapLedger,
    target_page_size: u64,
    expected_kind: TextArtifactMapKind,
) -> Result<(), TextArtifactDescriptorError> {
    let expected_protection = match expected_kind {
        TextArtifactMapKind::Text => TextArtifactMapProtection::ReadExecute,
        TextArtifactMapKind::Material => TextArtifactMapProtection::ReadOnly,
    };
    if map.kind != expected_kind || map.protection != expected_protection {
        return Err(TextArtifactDescriptorError::MapDisposition(expected_kind));
    }
    if map.content_bytes == 0
        || map.logical_bytes == 0
        || map.mapped_bytes == 0
        || map.section_count == 0
    {
        return Err(TextArtifactDescriptorError::MapEquation(expected_kind));
    }
    let logical = map
        .content_bytes
        .checked_add(map.internal_padding_bytes)
        .ok_or(TextArtifactDescriptorError::Overflow("map logical bytes"))?;
    let mapped = align_up_u64(map.logical_bytes, target_page_size)
        .ok_or(TextArtifactDescriptorError::Overflow("map mapped bytes"))?;
    let tail = mapped
        .checked_sub(map.logical_bytes)
        .ok_or(TextArtifactDescriptorError::Overflow("map tail padding"))?;
    if logical != map.logical_bytes || mapped != map.mapped_bytes || tail != map.tail_padding_bytes
    {
        return Err(TextArtifactDescriptorError::MapEquation(expected_kind));
    }
    Ok(())
}

fn align_up_u64(value: u64, alignment: u64) -> Option<u64> {
    value
        .checked_add(alignment.checked_sub(1)?)
        .map(|end| end & !(alignment - 1))
}

fn validate_sections(
    ledger: &TextArtifactLedger,
    sections: &[TextArtifactSection],
) -> Result<(), TextArtifactDescriptorError> {
    if sections.is_empty() {
        return Err(TextArtifactDescriptorError::SectionInventory);
    }
    let mut previous_source = None;
    for (index, section) in sections.iter().copied().enumerate() {
        let expected = dense_ordinal(index, "section ordinal")?;
        if section.ordinal.get() != expected {
            return Err(TextArtifactDescriptorError::SectionOrdinal {
                expected,
                actual: section.ordinal.get(),
            });
        }
        if section.source_section == 0
            || previous_source.is_some_and(|previous| previous >= section.source_section)
        {
            return Err(TextArtifactDescriptorError::SectionInventory);
        }
        previous_source = Some(section.source_section);
        if section.content_bytes == 0
            || section.requested_alignment == 0
            || !section.requested_alignment.is_power_of_two()
            || section.requested_alignment > ledger.target_page_size
            || section.verified_alignment != section.requested_alignment
            || !section
                .map_offset
                .is_multiple_of(section.verified_alignment)
        {
            return Err(TextArtifactDescriptorError::SectionPlacement {
                section: section.ordinal,
            });
        }
        let map = map_ledger(ledger, section.map)?;
        let end = section
            .map_offset
            .checked_add(section.content_bytes)
            .ok_or(TextArtifactDescriptorError::Overflow("section extent"))?;
        if end > map.logical_bytes {
            return Err(TextArtifactDescriptorError::SectionPlacement {
                section: section.ordinal,
            });
        }
    }
    validate_section_map(ledger.text, sections)?;
    match ledger.material {
        Some(material) => validate_section_map(material, sections)?,
        None if sections
            .iter()
            .any(|section| section.map == TextArtifactMapKind::Material) =>
        {
            return Err(TextArtifactDescriptorError::SectionInventory);
        }
        None => {}
    }
    Ok(())
}

fn validate_section_map(
    map: TextArtifactMapLedger,
    sections: &[TextArtifactSection],
) -> Result<(), TextArtifactDescriptorError> {
    let mut cursor = 0_u64;
    let mut content = 0_u64;
    let mut padding = 0_u64;
    let mut section_count = 0_u32;
    for section in sections
        .iter()
        .copied()
        .filter(|section| section.map == map.kind)
    {
        let expected_offset = align_up_u64(cursor, section.requested_alignment)
            .ok_or(TextArtifactDescriptorError::Overflow("section alignment"))?;
        if section.map_offset != expected_offset {
            return Err(TextArtifactDescriptorError::SectionPlacement {
                section: section.ordinal,
            });
        }
        padding = padding
            .checked_add(expected_offset - cursor)
            .ok_or(TextArtifactDescriptorError::Overflow("section padding"))?;
        content = content
            .checked_add(section.content_bytes)
            .ok_or(TextArtifactDescriptorError::Overflow("section content"))?;
        cursor = expected_offset
            .checked_add(section.content_bytes)
            .ok_or(TextArtifactDescriptorError::Overflow("section extent"))?;
        section_count = section_count
            .checked_add(1)
            .ok_or(TextArtifactDescriptorError::Overflow("map section count"))?;
    }
    if section_count != map.section_count
        || content != map.content_bytes
        || padding != map.internal_padding_bytes
        || cursor != map.logical_bytes
    {
        return Err(TextArtifactDescriptorError::MapEquation(map.kind));
    }
    Ok(())
}

fn validate_definitions(
    manifest: &ArtifactManifest,
    sections: &[TextArtifactSection],
    definitions: &[TextArtifactDefinition],
) -> Result<(), TextArtifactDescriptorError> {
    if definitions.len() != manifest.definitions().len() {
        return Err(TextArtifactDescriptorError::DefinitionInventory);
    }
    for (index, (actual, expected)) in definitions
        .iter()
        .copied()
        .zip(manifest.definitions())
        .enumerate()
    {
        let ordinal = dense_ordinal(index, "definition ordinal")?;
        if actual.ordinal.get() != ordinal {
            return Err(TextArtifactDescriptorError::DefinitionOrdinal {
                expected: ordinal,
                actual: actual.ordinal.get(),
            });
        }
        if actual.identity != expected.identity()
            || actual.entry_ordinal != expected.entry_ordinal()
            || actual.code_size != expected.code_size()
        {
            return Err(TextArtifactDescriptorError::DefinitionInventory);
        }
        let section = source_section(sections, actual.source_section)?;
        if section.map != TextArtifactMapKind::Text {
            return Err(TextArtifactDescriptorError::DefinitionPlacement {
                definition: actual.ordinal,
            });
        }
        let section_end = actual
            .section_relative_offset
            .checked_add(actual.code_size)
            .ok_or(TextArtifactDescriptorError::Overflow(
                "definition section extent",
            ))?;
        let text_offset = section
            .map_offset
            .checked_add(actual.section_relative_offset)
            .ok_or(TextArtifactDescriptorError::Overflow(
                "definition text offset",
            ))?;
        if section_end > section.content_bytes || text_offset != actual.text_offset {
            return Err(TextArtifactDescriptorError::DefinitionPlacement {
                definition: actual.ordinal,
            });
        }
    }
    validate_owned_coverage(
        TextArtifactMapKind::Text,
        sections,
        definitions.iter().map(|definition| {
            (
                definition.source_section,
                definition.section_relative_offset,
                definition.code_size,
            )
        }),
    )
}

fn validate_materials(
    manifest: &ArtifactManifest,
    ledger: &TextArtifactLedger,
    sections: &[TextArtifactSection],
    definitions: &[TextArtifactDefinition],
    materials: &[TextArtifactMaterial],
) -> Result<(), TextArtifactDescriptorError> {
    let expected_count = manifest
        .definitions()
        .iter()
        .try_fold(0_usize, |count, definition| {
            count.checked_add(definition.materials().len())
        })
        .ok_or(TextArtifactDescriptorError::Overflow("material count"))?;
    if materials.len() != expected_count || (materials.is_empty() != ledger.material.is_none()) {
        return Err(TextArtifactDescriptorError::MaterialInventory);
    }
    let mut index = 0_usize;
    for (definition_index, expected_definition) in manifest.definitions().iter().enumerate() {
        let definition_ordinal = TextArtifactDefinitionOrdinal::new(dense_ordinal(
            definition_index,
            "material definition ordinal",
        )?);
        for (material_index, expected_material) in
            expected_definition.materials().iter().enumerate()
        {
            let actual = materials[index];
            let material_ordinal = dense_ordinal(material_index, "material ordinal")?;
            if actual.definition != definition_ordinal
                || actual.ordinal != material_ordinal
                || actual.kind != expected_material.kind()
                || actual.byte_len != expected_material.byte_len()
            {
                return Err(TextArtifactDescriptorError::MaterialInventory);
            }
            if definitions
                .get(definition_index)
                .is_none_or(|definition| definition.identity != expected_definition.identity())
            {
                return Err(TextArtifactDescriptorError::MaterialInventory);
            }
            let section = source_section(sections, actual.source_section)?;
            if section.map != TextArtifactMapKind::Material {
                return Err(TextArtifactDescriptorError::MaterialPlacement {
                    definition: definition_ordinal,
                    ordinal: material_ordinal,
                });
            }
            let section_end = actual
                .section_relative_offset
                .checked_add(actual.byte_len)
                .ok_or(TextArtifactDescriptorError::Overflow(
                    "material section extent",
                ))?;
            let material_offset = section
                .map_offset
                .checked_add(actual.section_relative_offset)
                .ok_or(TextArtifactDescriptorError::Overflow("material map offset"))?;
            if section_end > section.content_bytes || material_offset != actual.material_offset {
                return Err(TextArtifactDescriptorError::MaterialPlacement {
                    definition: definition_ordinal,
                    ordinal: material_ordinal,
                });
            }
            index += 1;
        }
    }
    validate_owned_coverage(
        TextArtifactMapKind::Material,
        sections,
        materials.iter().map(|material| {
            (
                material.source_section,
                material.section_relative_offset,
                material.byte_len,
            )
        }),
    )
}

fn validate_relocations(
    manifest: &ArtifactManifest,
    ledger: &TextArtifactLedger,
    sections: &[TextArtifactSection],
    definitions: &[TextArtifactDefinition],
    relocations: &[TextArtifactRelocation],
) -> Result<(), TextArtifactDescriptorError> {
    if relocations.len() != manifest.relocations().len() {
        return Err(TextArtifactDescriptorError::RelocationInventory);
    }
    let mut relocation_bytes = 0_u64;
    for (index, (actual, expected)) in relocations
        .iter()
        .copied()
        .zip(manifest.relocations())
        .enumerate()
    {
        let ordinal = dense_ordinal(index, "relocation ordinal")?;
        if actual.ordinal.get() != ordinal {
            return Err(TextArtifactDescriptorError::RelocationOrdinal {
                expected: ordinal,
                actual: actual.ordinal.get(),
            });
        }
        if actual.relocation != *expected
            || actual.relocation.kind() != ArtifactRelocationKind::PltRelative
            || actual.relocation.encoding() != ArtifactRelocationEncoding::X86Branch
            || actual.relocation.size_bits() != 32
            || actual.relocation.addend() != -4
        {
            return Err(TextArtifactDescriptorError::RelocationInventory);
        }
        let source = definition_at(definitions, actual.source_definition, actual.ordinal)?;
        let target = definition_at(definitions, actual.target_definition, actual.ordinal)?;
        if source.identity != actual.relocation.source()
            || target.identity != actual.relocation.target()
            || source.source_section != actual.source_section
        {
            return Err(TextArtifactDescriptorError::RelocationClosure {
                relocation: actual.ordinal,
            });
        }
        let width = u64::from(actual.relocation.size_bits()) / 8;
        let definition_end = actual.relocation.offset().checked_add(width).ok_or(
            TextArtifactDescriptorError::Overflow("relocation definition extent"),
        )?;
        let expected_section_offset = source
            .section_relative_offset
            .checked_add(actual.relocation.offset())
            .ok_or(TextArtifactDescriptorError::Overflow(
                "relocation section offset",
            ))?;
        let expected_text_offset = source
            .text_offset
            .checked_add(actual.relocation.offset())
            .ok_or(TextArtifactDescriptorError::Overflow(
                "relocation text offset",
            ))?;
        let section = source_section(sections, actual.source_section)?;
        let section_end = actual.section_relative_offset.checked_add(width).ok_or(
            TextArtifactDescriptorError::Overflow("relocation section extent"),
        )?;
        let text_end =
            actual
                .text_offset
                .checked_add(width)
                .ok_or(TextArtifactDescriptorError::Overflow(
                    "relocation text extent",
                ))?;
        if definition_end > source.code_size
            || actual.section_relative_offset != expected_section_offset
            || actual.text_offset != expected_text_offset
            || section_end > section.content_bytes
            || text_end > ledger.text.logical_bytes
        {
            return Err(TextArtifactDescriptorError::RelocationPlacement {
                relocation: actual.ordinal,
            });
        }
        let displacement = i128::from(target.text_offset)
            .checked_sub(i128::from(actual.text_offset))
            .and_then(|value| value.checked_add(i128::from(actual.relocation.addend())))
            .ok_or(TextArtifactDescriptorError::Overflow(
                "relocation displacement",
            ))?;
        let expected_bytes = i32::try_from(displacement)
            .map_err(|_| TextArtifactDescriptorError::RelocationRange {
                relocation: actual.ordinal,
            })?
            .to_le_bytes();
        if actual.patched_bytes != expected_bytes {
            return Err(TextArtifactDescriptorError::RelocationBytes {
                relocation: actual.ordinal,
            });
        }
        relocation_bytes = relocation_bytes
            .checked_add(width)
            .ok_or(TextArtifactDescriptorError::Overflow("relocation bytes"))?;
    }
    if relocation_bytes != ledger.relocation_bytes {
        return Err(TextArtifactDescriptorError::RelocationBytesTotal);
    }
    Ok(())
}

fn validate_owned_coverage(
    kind: TextArtifactMapKind,
    sections: &[TextArtifactSection],
    ranges: impl Iterator<Item = (u32, u64, u64)> + Clone,
) -> Result<(), TextArtifactDescriptorError> {
    for section in sections.iter().filter(|section| section.map == kind) {
        let mut cursor = 0_u64;
        let expected_ranges = ranges
            .clone()
            .filter(|(source, _, _)| *source == section.source_section)
            .count();
        let mut consumed_ranges = 0_usize;
        while cursor < section.content_bytes {
            let mut next = None;
            for (_, start, len) in ranges
                .clone()
                .filter(|(source, _, _)| *source == section.source_section)
            {
                if start == cursor && next.replace(len).is_some() {
                    return Err(TextArtifactDescriptorError::OwnedCoverage {
                        section: section.ordinal,
                    });
                }
            }
            let Some(len) = next else {
                return Err(TextArtifactDescriptorError::OwnedCoverage {
                    section: section.ordinal,
                });
            };
            if len == 0 {
                return Err(TextArtifactDescriptorError::OwnedCoverage {
                    section: section.ordinal,
                });
            }
            cursor = cursor
                .checked_add(len)
                .ok_or(TextArtifactDescriptorError::Overflow(
                    "owned section coverage",
                ))?;
            if cursor > section.content_bytes {
                return Err(TextArtifactDescriptorError::OwnedCoverage {
                    section: section.ordinal,
                });
            }
            consumed_ranges += 1;
        }
        if cursor != section.content_bytes || consumed_ranges != expected_ranges {
            return Err(TextArtifactDescriptorError::OwnedCoverage {
                section: section.ordinal,
            });
        }
    }
    if ranges.clone().any(|(source, _, _)| {
        !sections
            .iter()
            .any(|section| section.map == kind && section.source_section == source)
    }) {
        return Err(TextArtifactDescriptorError::SectionInventory);
    }
    Ok(())
}

fn dense_ordinal(index: usize, what: &'static str) -> Result<u32, TextArtifactDescriptorError> {
    u32::try_from(index).map_err(|_| TextArtifactDescriptorError::Overflow(what))
}

fn map_ledger(
    ledger: &TextArtifactLedger,
    kind: TextArtifactMapKind,
) -> Result<TextArtifactMapLedger, TextArtifactDescriptorError> {
    match kind {
        TextArtifactMapKind::Text => Ok(ledger.text),
        TextArtifactMapKind::Material => ledger
            .material
            .ok_or(TextArtifactDescriptorError::SectionInventory),
    }
}

fn source_section(
    sections: &[TextArtifactSection],
    source: u32,
) -> Result<TextArtifactSection, TextArtifactDescriptorError> {
    sections
        .iter()
        .copied()
        .find(|section| section.source_section == source)
        .ok_or(TextArtifactDescriptorError::UnknownSourceSection(source))
}

fn definition_at(
    definitions: &[TextArtifactDefinition],
    ordinal: TextArtifactDefinitionOrdinal,
    relocation: TextArtifactRelocationOrdinal,
) -> Result<TextArtifactDefinition, TextArtifactDescriptorError> {
    definitions
        .get(
            usize::try_from(ordinal.get()).map_err(|_| {
                TextArtifactDescriptorError::Overflow("definition ordinal conversion")
            })?,
        )
        .copied()
        .ok_or(TextArtifactDescriptorError::RelocationClosure { relocation })
}

/// Why a backend-neutral text-artifact descriptor is inconsistent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextArtifactDescriptorError {
    /// The product has no admitted descriptor contract.
    UnsupportedProduct(NativeExecutionProduct),
    /// The target has no admitted descriptor contract.
    UnsupportedTarget,
    /// Checked byte or ordinal arithmetic overflowed.
    Overflow(&'static str),
    /// Target page size was zero or not a power of two.
    TargetPageSize,
    /// A map had the wrong family or final protection.
    MapDisposition(TextArtifactMapKind),
    /// A map's content, logical, mapped, or padding equation failed.
    MapEquation(TextArtifactMapKind),
    /// Cross-map logical, mapped, or padding totals were not exact.
    AggregateMapBytes,
    /// The canonical manifest descriptor extent was not exact.
    DescriptorBytes,
    /// The separately retained canonical key extent was not exact.
    CanonicalKeyBytes,
    /// One retained boxed inventory extent was not exact.
    InventoryBytes,
    /// The inline descriptor payload did not equal its concrete type size.
    SchemaOwnerBytes,
    /// One retained schema, heap, or total-requested equation failed.
    RetainedBytes,
    /// Temporary object accounting disagreed with the manifest identity.
    TransientBytes,
    /// Source maps were not typed absent with a zero payload.
    SourceMapDisposition,
    /// Platform unwind was not typed unregistered with a zero payload.
    PlatformUnwindDisposition,
    /// The complete unavailable-cost inventory was not present exactly once.
    UnavailableCosts,
    /// Semantic-material bytes disagreed with the material map.
    MaterialBytes,
    /// The section inventory was empty, reordered, duplicated, or incomplete.
    SectionInventory,
    /// A section ordinal was not dense.
    SectionOrdinal {
        /// Expected zero-based ordinal.
        expected: u32,
        /// Supplied ordinal.
        actual: u32,
    },
    /// A section extent or alignment did not close within its mapping.
    SectionPlacement {
        /// Dense section ordinal.
        section: TextArtifactSectionOrdinal,
    },
    /// The definition inventory disagreed with the canonical manifest.
    DefinitionInventory,
    /// A definition ordinal was not dense.
    DefinitionOrdinal {
        /// Expected zero-based ordinal.
        expected: u32,
        /// Supplied ordinal.
        actual: u32,
    },
    /// A definition did not fit its source section and text coordinates.
    DefinitionPlacement {
        /// Dense definition ordinal.
        definition: TextArtifactDefinitionOrdinal,
    },
    /// The material inventory disagreed with the canonical manifest.
    MaterialInventory,
    /// A material did not fit its source section and mapping coordinates.
    MaterialPlacement {
        /// Dense owning-definition ordinal.
        definition: TextArtifactDefinitionOrdinal,
        /// Dense material ordinal within the definition.
        ordinal: u32,
    },
    /// Definition or material ranges did not cover one section exactly.
    OwnedCoverage {
        /// Dense source-section ordinal.
        section: TextArtifactSectionOrdinal,
    },
    /// A retained source section was not present in the section inventory.
    UnknownSourceSection(u32),
    /// The relocation inventory disagreed with the canonical manifest.
    RelocationInventory,
    /// A relocation ordinal was not dense.
    RelocationOrdinal {
        /// Expected zero-based ordinal.
        expected: u32,
        /// Supplied ordinal.
        actual: u32,
    },
    /// A relocation source or target ordinal did not resolve within this artifact.
    RelocationClosure {
        /// Dense relocation ordinal.
        relocation: TextArtifactRelocationOrdinal,
    },
    /// A relocation field crossed its definition, section, or text extent.
    RelocationPlacement {
        /// Dense relocation ordinal.
        relocation: TextArtifactRelocationOrdinal,
    },
    /// A relocation displacement did not fit its admitted field width.
    RelocationRange {
        /// Dense relocation ordinal.
        relocation: TextArtifactRelocationOrdinal,
    },
    /// Retained relocation bytes did not equal the closed ordinal graph.
    RelocationBytes {
        /// Dense relocation ordinal.
        relocation: TextArtifactRelocationOrdinal,
    },
    /// The relocation byte ledger did not equal the field-width sum.
    RelocationBytesTotal,
}

impl fmt::Display for TextArtifactDescriptorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "text artifact descriptor rejected: {self:?}")
    }
}

impl std::error::Error for TextArtifactDescriptorError {}
