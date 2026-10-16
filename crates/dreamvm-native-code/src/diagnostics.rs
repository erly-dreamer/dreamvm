//! Backend-neutral identity and source vocabulary for native diagnostics.
//!
//! These values identify diagnostic records. They are not part of the native
//! runtime ABI or the persistent artifact manifest.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::{
    ArtifactDimensions, ArtifactKeyDigest, ArtifactMaterialKind, CpuProfile, Fingerprint,
    HelperOrdinal, NativeFunctionIdentity, NativeFunctionRole, NativeHelper,
    PersistentArtifactError, PersistentArtifactKey,
};
use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};

/// Version of the native diagnostic sidecar vocabulary.
///
/// This version is intentionally independent from the runtime ABI, artifact
/// key, and object-manifest versions. Increment it when a persisted diagnostic
/// record changes meaning or encoding.
pub const NATIVE_DIAGNOSTIC_SCHEMA_VERSION: u32 = 1;

/// Exact encoding accepted by [`NativeDiagnosticRecord::decode`].
pub const NATIVE_DIAGNOSTIC_ENCODING_VERSION: u32 = 1;

const NATIVE_DIAGNOSTIC_MAGIC: &[u8; 8] = b"DREAMNDG";

/// Definition identity shared by matched AOT and JIT front halves.
///
/// Raw-BEAM definitions can be compared across tiers. A synthetic source is
/// process-local and remains useful for one live diagnostic capture, but it is
/// not a durable cross-process join key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SharedNativeDefinitionIdentity {
    source: BeamSourceIdentity,
    function: NativeFunctionIdentity,
}

impl SharedNativeDefinitionIdentity {
    /// Construct a shared definition identity.
    pub const fn new(source: BeamSourceIdentity, function: NativeFunctionIdentity) -> Self {
        Self { source, function }
    }

    /// Return the exact source generation.
    pub const fn source(self) -> BeamSourceIdentity {
        self.source
    }

    /// Return the entry-label and native-role identity within the module.
    pub const fn function(self) -> NativeFunctionIdentity {
        self.function
    }

    /// Return whether this identity can be joined across processes and tiers.
    pub const fn is_durable(self) -> bool {
        matches!(self.source, BeamSourceIdentity::RawBeam(_))
    }
}

/// Backend product that emitted one diagnostic definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticProduct {
    /// A definition compiled into the process-local live JIT arena.
    LiveJit,
    /// A definition emitted into one deterministic static artifact.
    StaticArtifact(ArtifactKeyDigest),
}

/// Human navigation data for one BEAM definition.
///
/// MFA text is not a durable definition identity. Atom spelling is retained so
/// maintainers can navigate a diagnostic record without consulting a separate
/// atom table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticMfa {
    module: String,
    function: String,
    arity: u32,
    entry_label: u32,
}

impl NativeDiagnosticMfa {
    /// Construct human-readable module, function, arity, and entry navigation
    /// data.
    pub fn new(
        module: impl Into<String>,
        function: impl Into<String>,
        arity: u32,
        entry_label: u32,
    ) -> Self {
        Self {
            module: module.into(),
            function: function.into(),
            arity,
            entry_label,
        }
    }

    /// Return the module atom spelling.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Return the function atom spelling.
    pub fn function(&self) -> &str {
        &self.function
    }

    /// Return the function arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Return the BEAM entry label for this navigation target.
    pub const fn entry_label(&self) -> u32 {
        self.entry_label
    }
}

/// Exact identity and navigation data for one native diagnostic definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticDefinition {
    shared: SharedNativeDefinitionIdentity,
    product: NativeDiagnosticProduct,
    navigation: Vec<NativeDiagnosticMfa>,
}

impl NativeDiagnosticDefinition {
    /// Construct a live-JIT diagnostic identity.
    ///
    /// Live JIT compilation accepts both exact raw BEAM and process-local
    /// synthetic modules. Only the raw-BEAM form is a durable AOT/JIT join key.
    pub fn live_jit(
        source: BeamSourceIdentity,
        function: NativeFunctionIdentity,
        navigation: Vec<NativeDiagnosticMfa>,
    ) -> Self {
        Self {
            shared: SharedNativeDefinitionIdentity::new(source, function),
            product: NativeDiagnosticProduct::LiveJit,
            navigation,
        }
    }

    /// Construct a static-artifact diagnostic identity.
    ///
    /// Static artifacts require an exact raw-BEAM source by construction.
    pub fn static_artifact(
        source: RawBeamSha256,
        artifact: ArtifactKeyDigest,
        function: NativeFunctionIdentity,
        navigation: Vec<NativeDiagnosticMfa>,
    ) -> Self {
        Self {
            shared: SharedNativeDefinitionIdentity::new(
                BeamSourceIdentity::RawBeam(source),
                function,
            ),
            product: NativeDiagnosticProduct::StaticArtifact(artifact),
            navigation,
        }
    }

    /// Return the identity compared across matched AOT and JIT front halves.
    pub const fn shared(&self) -> SharedNativeDefinitionIdentity {
        self.shared
    }

    /// Return the backend product that emitted this definition.
    pub const fn product(&self) -> NativeDiagnosticProduct {
        self.product
    }

    /// Return human-readable MFA navigation targets.
    ///
    /// An internal shared definition can cover multiple BEAM functions, so
    /// navigation is an ordered collection rather than part of identity.
    pub fn navigation(&self) -> &[NativeDiagnosticMfa] {
        &self.navigation
    }
}

/// Compiler-generated source category with no direct BEAM instruction offset.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntheticSourceKind {
    /// Native entry and frame setup outside a lowered BEAM instruction.
    EntrySetup = 1,
    /// A native wrapper's argument or target setup.
    WrapperSetup = 2,
    /// Definition prologue outside entry setup.
    Prologue = 3,
    /// Definition epilogue and return plumbing.
    Epilogue = 4,
    /// A specialization or semantic guard.
    Guard = 5,
    /// Reduction-accounting machinery.
    Reduction = 6,
    /// Yield and native-resume machinery.
    Yield = 7,
    /// Error or unwind construction.
    Error = 8,
    /// Interpreter replay or native deoptimization machinery.
    Deopt = 9,
    /// Runtime-material lookup or projection.
    Material = 10,
    /// Local native-context lookup or projection.
    LocalContext = 11,
}

/// Origin named by one definition-local source-table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeSourceLocation {
    /// Original instruction offset in the lowered `DreamModule` instruction
    /// stream.
    BeamInstruction {
        /// Exact offset in the module instruction stream.
        offset: u64,
    },
    /// Compiler-generated code associated with a named semantic category.
    Synthetic {
        /// Stable compiler-generated semantic category.
        kind: SyntheticSourceKind,
        /// Closest originating BEAM instruction when one exists.
        nearest_beam_offset: Option<u64>,
    },
}

/// Dense definition-local identifier stored in Cranelift's `SourceLoc` bits.
///
/// The sidecar resolves this value through its source table. It does not pack a
/// BEAM offset or compiler-generated category into Cranelift's 32-bit field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeSourceId(u32);

impl NativeSourceId {
    /// Construct an identifier from a dense source-table index.
    ///
    /// The all-ones value is reserved for Cranelift's unattributed default.
    pub const fn from_index(index: usize) -> Option<Self> {
        if index < u32::MAX as usize {
            Some(Self(index as u32))
        } else {
            None
        }
    }

    /// Return the dense source-table index.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Return the opaque bits to attach to a Cranelift instruction.
    pub const fn cranelift_bits(self) -> u32 {
        self.0
    }

    /// Decode an identifier carried through Cranelift.
    ///
    /// Cranelift's all-ones default returns `None` so diagnostics cannot
    /// silently treat unattributed code as a source-table entry.
    pub const fn from_cranelift_bits(bits: u32) -> Option<Self> {
        if bits == u32::MAX {
            None
        } else {
            Some(Self(bits))
        }
    }
}

/// One dense source-table entry for a native definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeSourceSite {
    id: NativeSourceId,
    origin: NativeSourceLocation,
}

impl NativeSourceSite {
    /// Construct a source-table entry.
    pub const fn new(id: NativeSourceId, origin: NativeSourceLocation) -> Self {
        Self { id, origin }
    }

    /// Return the identifier attached to Cranelift instructions.
    pub const fn id(self) -> NativeSourceId {
        self.id
    }

    /// Return the BEAM or compiler-generated origin.
    pub const fn origin(self) -> NativeSourceLocation {
        self.origin
    }
}

/// Backend family that produced a native diagnostic record.
///
/// The output product remains separate because one lowering backend can feed
/// both the live JIT and the static object emitter.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticBackend {
    /// DREAM's Cranelift lowering and code-generation adapter.
    Cranelift = 1,
}

/// Calling convention selected for a recipe body.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticCallingConvention {
    /// Target-default System V entry convention.
    SystemV = 1,
    /// Cranelift tail-call convention used by a recursion body.
    Tail = 2,
}

/// Typed lowering recipe used to produce one native definition.
///
/// This vocabulary describes semantic recipe selection without exposing a
/// Cranelift IR or module type. Member lists are canonical when nonempty,
/// strictly increasing, and inclusive of the selected entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeEmissionRecipe {
    /// Lower one ordinary BEAM entry.
    Ordinary {
        /// BEAM entry label lowered by the recipe.
        entry_label: u32,
    },
    /// Lower the specialized list-filter remainder loop.
    ListFilterRemNeZero {
        /// BEAM entry label lowered by the recipe.
        entry_label: u32,
        /// Exact packed cost-policy input consumed by lowering.
        cost_pack: u64,
    },
    /// Lower a recursion body shared by one strongly connected component.
    RecursionBody {
        /// Canonical member entry labels.
        members: Vec<u32>,
        /// Member selected when entering this definition.
        selected_entry: u32,
        /// Calling convention selected for the body.
        calling_convention: NativeDiagnosticCallingConvention,
    },
    /// Lower an ordinary entry wrapper that calls a tail body.
    TailEntryWrapper {
        /// Wrapped tail-body definition.
        body: NativeFunctionIdentity,
    },
    /// Lower a direct body for one member of a fused non-tail component.
    FusedCall {
        /// Canonical member entry labels.
        members: Vec<u32>,
        /// Member selected when entering this definition.
        selected_entry: u32,
    },
    /// Lower the shared body for a fused non-tail component.
    FusedSharedBody {
        /// Canonical member entry labels.
        members: Vec<u32>,
    },
    /// Lower an ordinary entry wrapper selecting a shared fused body.
    FusedEntryWrapper {
        /// BEAM entry label selected by the wrapper.
        entry_label: u32,
        /// Wrapped fused-body definition.
        body: NativeFunctionIdentity,
    },
    /// Lower a direct tail body for one member of a fused component.
    FusedTail {
        /// Canonical member entry labels.
        members: Vec<u32>,
        /// Member selected when entering this definition.
        selected_entry: u32,
    },
}

/// Native value named by type-evidence diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticValue {
    /// BEAM X register.
    X(u32),
    /// BEAM Y register.
    Y(u32),
    /// Definition-local compiler temporary.
    Temporary(u32),
    /// Result produced at the attributed source site.
    Result,
}

/// Backend-neutral type fact available to native lowering.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeTypeFact {
    /// Value is an atom.
    Atom = 1,
    /// Value is a boolean atom.
    Boolean = 2,
    /// Value is an integer.
    Integer = 3,
    /// Value is a tagged small integer.
    SmallInteger = 4,
    /// Value is a nonzero integer.
    NonZeroInteger = 5,
    /// Value is a float.
    Float = 6,
    /// Value is an integer or float.
    Number = 7,
    /// Value is a list, including the empty list.
    List = 8,
    /// Value is a nonempty list.
    NonEmptyList = 9,
    /// Value is a tuple.
    Tuple = 10,
    /// Value is a map.
    Map = 11,
    /// Value is a bitstring.
    Bitstring = 12,
    /// Value is a byte-aligned binary.
    Binary = 13,
}

/// Dense definition-local identity of one available type fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeTypeFactId(u32);

impl NativeTypeFactId {
    /// Construct an identifier from a dense fact inventory index.
    pub const fn from_index(index: usize) -> Option<Self> {
        if index < u32::MAX as usize {
            Some(Self(index as u32))
        } else {
            None
        }
    }

    /// Return the dense fact inventory index.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Semantic guard family emitted or removed by native lowering.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeGuardKind {
    /// Tag or broad runtime type check.
    Type = 1,
    /// Small-integer representation check.
    SmallInteger = 2,
    /// Arithmetic overflow check.
    Overflow = 3,
    /// Nonzero divisor check.
    NonZero = 4,
    /// Bounds check.
    Bounds = 5,
    /// Shape or arity check.
    Shape = 6,
}

/// Whether lowering retained a semantic guard.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeGuardDisposition {
    /// Runtime guard remains in generated code.
    Emitted = 1,
    /// A trusted fact proves the guard and lowering removes it.
    Elided = 2,
}

/// Native control-transfer category selected by lowering.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeExitKind {
    /// Normal native return.
    Return = 1,
    /// Reduction-budget exhaustion.
    Reduction = 2,
    /// Scheduler yield with a resumable continuation.
    Yield = 3,
    /// BEAM error or unwind.
    Error = 4,
    /// Interpreter replay or deoptimization.
    Deopt = 5,
}

/// One ordered semantic decision made while lowering a definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeSemanticDecision {
    /// A type fact is available at one source site.
    TypeFactAvailable {
        /// Dense identity used by later consumption decisions.
        fact_id: NativeTypeFactId,
        /// Attributed source-table entry.
        source: NativeSourceId,
        /// Value constrained by the fact.
        value: NativeDiagnosticValue,
        /// Available type fact.
        fact: NativeTypeFact,
    },
    /// Lowering consumes an available type fact.
    TypeFactConsumed {
        /// Earlier available fact consumed by lowering.
        fact_id: NativeTypeFactId,
        /// Attributed source-table entry.
        source: NativeSourceId,
    },
    /// Lowering emits or elides a semantic guard.
    Guard {
        /// Attributed source-table entry.
        source: NativeSourceId,
        /// Guard family.
        kind: NativeGuardKind,
        /// Whether the runtime guard remains.
        disposition: NativeGuardDisposition,
    },
    /// Lowering selects one stable runtime helper.
    HelperCall {
        /// Attributed source-table entry.
        source: NativeSourceId,
        /// Stable helper catalog operation.
        helper: NativeHelper,
    },
    /// Lowering projects one runtime material.
    Materialization {
        /// Attributed source-table entry.
        source: NativeSourceId,
        /// Persistent material family.
        kind: ArtifactMaterialKind,
        /// Definition-local dense material ordinal.
        ordinal: u32,
    },
    /// Lowering creates one native control-transfer path.
    Exit {
        /// Attributed source-table entry.
        source: NativeSourceId,
        /// Semantic exit category.
        kind: NativeExitKind,
    },
}

/// Content-addressed UTF-8 compiler evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticText {
    value: String,
    sha256: Fingerprint,
}

impl NativeDiagnosticText {
    /// Construct text and bind its exact UTF-8 bytes to SHA-256.
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let sha256 = Fingerprint::new(Sha256::digest(value.as_bytes()).into());
        Self { value, sha256 }
    }

    /// Return the exact text.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Return the digest of the exact UTF-8 bytes.
    pub const fn sha256(&self) -> Fingerprint {
        self.sha256
    }
}

/// Content-addressed binary compiler evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticBytes {
    value: Vec<u8>,
    sha256: Fingerprint,
}

/// Canonical persistent key carried by a standalone diagnostic record.
///
/// The bytes preserve exact compiler, toolchain, target, code-generation,
/// runtime, capability, and ABI provenance. Construction reuses the artifact
/// key's strict decoder rather than defining a second interpretation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticArtifactKey {
    canonical_bytes: Vec<u8>,
    raw_beam: RawBeamSha256,
    digest: ArtifactKeyDigest,
}

impl NativeDiagnosticArtifactKey {
    /// Capture one validated persistent key in canonical form.
    pub fn new(key: &PersistentArtifactKey) -> Self {
        let canonical_bytes = key.canonical_bytes();
        Self {
            digest: ArtifactKeyDigest::new(Sha256::digest(&canonical_bytes).into()),
            canonical_bytes,
            raw_beam: key.beam(),
        }
    }

    /// Return the exact canonical persistent-key bytes.
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.canonical_bytes
    }

    /// Return the raw BEAM identity decoded from the key.
    pub const fn raw_beam(&self) -> RawBeamSha256 {
        self.raw_beam
    }

    /// Return the artifact digest of the canonical key.
    pub const fn digest(&self) -> ArtifactKeyDigest {
        self.digest
    }

    /// Decode the complete persistent key for standalone inspection.
    ///
    /// # Panics
    ///
    /// Panics if the stored canonical bytes do not decode. They are validated
    /// when the carrier is constructed and are not reachable for mutation
    /// afterwards, so this is an invariant break inside the type rather than
    /// anything a caller can provoke.
    pub fn decode_key(&self) -> PersistentArtifactKey {
        PersistentArtifactKey::decode_canonical(&self.canonical_bytes)
            .expect("diagnostic artifact key is validated at construction")
    }

    fn decode(bytes: Vec<u8>) -> Result<Self, NativeDiagnosticError> {
        let key = PersistentArtifactKey::decode_canonical(&bytes)
            .map_err(|_| NativeDiagnosticError::InvalidArtifactKey)?;
        Ok(Self {
            digest: ArtifactKeyDigest::new(Sha256::digest(&bytes).into()),
            canonical_bytes: bytes,
            raw_beam: key.beam(),
        })
    }
}

/// Exact provenance of the producer that compiled one diagnostic record.
///
/// This contract carries the schema, compiler and flags, target and ISA,
/// code-generation policy, runtime profile, capabilities, and ABI fingerprints
/// that actually produced the captured definition or rejection. Its private
/// encoding reuses the strict persistent-key codec as a validated carrier, but
/// this value is not an artifact key and has no artifact identity. A live JIT
/// producer can therefore differ honestly from its optional static comparison
/// key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticProducerIdentity {
    canonical_contract: Vec<u8>,
    raw_beam: RawBeamSha256,
    fingerprint: Fingerprint,
}

impl NativeDiagnosticProducerIdentity {
    /// Capture exact producer dimensions for one raw-BEAM source.
    ///
    /// # Errors
    ///
    /// Returns [`PersistentArtifactError::RequiredProductFingerprints`] for
    /// dimensions of a selected product: those keys also commit to
    /// producer-specific and layout fingerprints that dimensions alone do not
    /// carry, and the diagnostic schema describes only the legacy product.
    pub fn new(
        raw_beam: RawBeamSha256,
        dimensions: ArtifactDimensions,
    ) -> Result<Self, PersistentArtifactError> {
        let key =
            PersistentArtifactKey::try_new(BeamSourceIdentity::RawBeam(raw_beam), dimensions)?;
        let canonical_contract = key.canonical_bytes();
        Ok(Self {
            fingerprint: Fingerprint::new(Sha256::digest(&canonical_contract).into()),
            canonical_contract,
            raw_beam,
        })
    }

    /// Return the raw BEAM source compiled by this producer.
    pub const fn raw_beam(&self) -> RawBeamSha256 {
        self.raw_beam
    }

    /// Return the exact canonical producer-contract bytes.
    pub fn canonical_contract(&self) -> &[u8] {
        &self.canonical_contract
    }

    /// Return a neutral SHA-256 fingerprint of the producer contract.
    pub const fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    /// Recover the complete producer dimensions.
    ///
    /// # Panics
    ///
    /// Panics if the stored canonical contract does not decode, on the same
    /// terms as [`NativeDiagnosticArtifactKey::decode_key`]: it is validated
    /// at construction and immutable thereafter.
    pub fn dimensions(&self) -> ArtifactDimensions {
        PersistentArtifactKey::decode_canonical(&self.canonical_contract)
            .expect("diagnostic producer contract is validated at construction")
            .into_dimensions()
    }

    fn decode(bytes: Vec<u8>) -> Result<Self, NativeDiagnosticError> {
        let key = PersistentArtifactKey::decode_canonical(&bytes)
            .map_err(|_| NativeDiagnosticError::InvalidProducerIdentity)?;
        Ok(Self {
            fingerprint: Fingerprint::new(Sha256::digest(&bytes).into()),
            canonical_contract: bytes,
            raw_beam: key.beam(),
        })
    }
}

impl NativeDiagnosticBytes {
    /// Construct bytes and bind them to SHA-256.
    pub fn new(value: impl Into<Vec<u8>>) -> Self {
        let value = value.into();
        let sha256 = Fingerprint::new(Sha256::digest(&value).into());
        Self { value, sha256 }
    }

    /// Return the exact bytes.
    pub fn value(&self) -> &[u8] {
        &self.value
    }

    /// Return the digest of the exact bytes.
    pub const fn sha256(&self) -> Fingerprint {
        self.sha256
    }
}

/// Placement of captured machine code within its producer's product.
///
/// Placement is navigation evidence only. In particular, a live address never
/// participates in canonical CLIF or semantic-decision comparison.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeCodePlacement {
    /// Finalized process-local JIT address, useful only within that capture.
    LiveAddress(u64),
    /// Offset within one named static object section.
    ObjectSection {
        /// Object section name.
        section: String,
        /// Byte offset from the start of that section.
        offset: u64,
    },
}

/// Machine-code byte range attributed to one source-table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeMachineSourceRange {
    /// Inclusive byte offset in the captured machine code.
    pub start: u32,
    /// Exclusive byte offset in the captured machine code.
    pub end: u32,
    /// Definition-local source-table entry.
    pub source: NativeSourceId,
}

/// Backend-neutral relocation family retained for inspection.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticRelocationKind {
    /// Direct native call.
    Call = 1,
    /// Absolute address or data reference.
    Absolute = 2,
    /// Program-counter-relative address or data reference.
    PcRelative = 3,
    /// Global-offset-table-relative reference.
    GotRelative = 4,
}

/// Relocation target retained without exposing a backend entity reference.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticRelocationTarget {
    /// Another native definition in the same captured graph.
    Definition(NativeFunctionIdentity),
    /// Stable runtime helper catalog operation.
    Helper(NativeHelper),
    /// Backend or object symbol that has no shared typed identity.
    Symbol(String),
}

/// One relocation associated with the captured machine bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticRelocation {
    /// Byte offset of the relocated field.
    pub offset: u32,
    /// Width of the relocated field in bytes.
    pub width: u8,
    /// Backend-neutral relocation family.
    pub kind: NativeDiagnosticRelocationKind,
    /// Exact backend relocation spelling or encoding name.
    pub backend_kind: String,
    /// Typed or named relocation target.
    pub target: NativeDiagnosticRelocationTarget,
    /// Signed relocation addend.
    pub addend: i64,
}

/// Owned compiler evidence captured after definition and before context clear.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeCompilerEvidence {
    /// CLIF immediately before backend definition.
    pub raw_clif: NativeDiagnosticText,
    /// Canonical comparison CLIF with product-specific names normalized.
    pub canonical_clif: NativeDiagnosticText,
    /// Optional backend VCode or equivalent post-legalization display.
    pub vcode: Option<NativeDiagnosticText>,
    /// Exact compiled machine bytes.
    pub machine_code: NativeDiagnosticBytes,
    /// Placement metadata retained outside comparison identity.
    pub placement: NativeCodePlacement,
    /// Ordered machine ranges attributed through the source table.
    pub source_ranges: Vec<NativeMachineSourceRange>,
    /// Backend-reported offset from the nominal frame to the frame pointer.
    ///
    /// Schema 1 requires Cranelift's stackslot inventory to be empty. A
    /// producer that observes any stackslot must reject capture or upgrade the
    /// schema rather than discarding it.
    pub frame_to_fp_offset: u32,
    /// Required code alignment in bytes.
    pub alignment: u32,
    /// Ordered relocation inventory.
    pub relocations: Vec<NativeDiagnosticRelocation>,
}

/// Phase in which a native definition was rejected.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeRejectionPhase {
    /// Native admission and shape classification.
    Admission = 1,
    /// Closed definition-graph planning.
    Planning = 2,
    /// BEAM-to-native lowering.
    Lowering = 3,
    /// Backend IR verification.
    Verification = 4,
    /// Backend definition or object declaration.
    Definition = 5,
    /// Machine-code compilation.
    Compilation = 6,
    /// JIT finalization or object finishing.
    Finalization = 7,
}

/// Stable rejection family for an uncompiled native entry.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeRejectionReason {
    /// BEAM opcode is not admitted by native lowering.
    UnsupportedOpcode = 1,
    /// Function or graph shape is outside the admitted subset.
    UnsupportedShape = 2,
    /// Required trustworthy type evidence is unavailable.
    MissingTypeFact = 3,
    /// Supplied type evidence is inconsistent or unusable.
    InvalidTypeFact = 4,
    /// Required runtime helper is unavailable.
    UnavailableHelper = 5,
    /// Target profile is unsupported.
    UnsupportedTarget = 6,
    /// Backend reports a definition or compilation failure.
    BackendFailure = 7,
    /// Backend verification rejects the generated IR.
    VerificationFailure = 8,
    /// A compiler correctness bound is exceeded.
    ResourceLimit = 9,
}

/// Successfully emitted durable native definition diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDefinitionDiagnostic {
    /// Exact definition and product identity.
    pub definition: NativeDiagnosticDefinition,
    /// Exact identity of the producer that compiled this record.
    pub producer: NativeDiagnosticProducerIdentity,
    /// Optional static artifact selected solely for matched comparison.
    pub comparison_artifact: Option<NativeDiagnosticArtifactKey>,
    /// Backend family that produced the record.
    pub backend: NativeDiagnosticBackend,
    /// Typed lowering recipe.
    pub recipe: NativeEmissionRecipe,
    /// Linker or JIT symbol assigned by the producer.
    pub symbol: String,
    /// Static catalog ordinal, absent for internal bodies and live definitions.
    pub catalog_entry: Option<u32>,
    /// Dense definition-local source table.
    pub sources: Vec<NativeSourceSite>,
    /// Ordered semantic lowering decisions.
    pub decisions: Vec<NativeSemanticDecision>,
    /// Owned post-definition compiler evidence.
    pub evidence: Box<NativeCompilerEvidence>,
}

/// Durable rejection diagnostic for one exact raw-BEAM entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeRejectionDiagnostic {
    /// Exact source bytes that were rejected.
    pub raw_beam: RawBeamSha256,
    /// Exact identity of the producer that rejected this record.
    pub producer: NativeDiagnosticProducerIdentity,
    /// Optional static artifact selected solely for matched comparison.
    pub comparison_artifact: Option<NativeDiagnosticArtifactKey>,
    /// Backend family that rejected the entry.
    pub backend: NativeDiagnosticBackend,
    /// Product whose compilation rejected the entry.
    pub product: NativeDiagnosticProduct,
    /// Rejected BEAM entry label.
    pub entry_label: u32,
    /// Human-readable MFA navigation targets.
    pub navigation: Vec<NativeDiagnosticMfa>,
    /// Phase that rejected the entry.
    pub phase: NativeRejectionPhase,
    /// Stable rejection family.
    pub reason: NativeRejectionReason,
    /// Exact producer detail for maintainer diagnosis.
    pub detail: String,
    /// Nearest source location known before rejection.
    pub source: Option<NativeSourceLocation>,
}

/// One independently versioned persisted native diagnostic record.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticRecord {
    /// Successfully emitted native definition.
    Definition(NativeDefinitionDiagnostic),
    /// Native definition rejected before emission completed.
    Rejection(NativeRejectionDiagnostic),
}

/// Hard correctness bounds for one decoded native diagnostic record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeDiagnosticDecodeLimits {
    /// Maximum complete record size.
    pub max_record_bytes: usize,
    /// Maximum UTF-8 bytes in any one string or text blob.
    pub max_string_bytes: usize,
    /// Maximum canonical artifact-key or producer-contract carrier bytes.
    pub max_artifact_key_bytes: usize,
    /// Maximum MFA navigation entries.
    pub max_navigation_entries: usize,
    /// Maximum source-table entries.
    pub max_source_entries: usize,
    /// Maximum semantic decisions.
    pub max_decisions: usize,
    /// Maximum captured machine-code bytes.
    pub max_machine_code_bytes: usize,
    /// Maximum attributed machine-code ranges.
    pub max_source_ranges: usize,
    /// Maximum relocation entries.
    pub max_relocations: usize,
    /// Maximum member entries in one recipe.
    pub max_recipe_members: usize,
}

impl Default for NativeDiagnosticDecodeLimits {
    fn default() -> Self {
        Self {
            max_record_bytes: 256 * 1024 * 1024,
            max_string_bytes: 64 * 1024 * 1024,
            max_artifact_key_bytes: 16 * 1024 * 1024,
            max_navigation_entries: 1_048_576,
            max_source_entries: 16_777_216,
            max_decisions: 16_777_216,
            max_machine_code_bytes: 128 * 1024 * 1024,
            max_source_ranges: 16_777_216,
            max_relocations: 16_777_216,
            max_recipe_members: 1_048_576,
        }
    }
}

/// Strict native diagnostic construction or decoding failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeDiagnosticError {
    /// Complete record exceeds the configured byte bound.
    RecordTooLarge {
        /// Actual byte length.
        actual: usize,
        /// Configured maximum byte length.
        maximum: usize,
    },
    /// Input ends before the declared value is complete.
    Truncated,
    /// Record magic is not the native diagnostic magic.
    InvalidMagic,
    /// Encoding version is not supported.
    UnsupportedEncodingVersion(u32),
    /// Schema version is not supported.
    UnsupportedSchemaVersion(u32),
    /// Reserved fields are nonzero.
    NonzeroReserved,
    /// A discriminant is not defined by this schema.
    UnknownTag {
        /// Schema field containing the unknown tag.
        field: &'static str,
        /// Unknown numeric tag.
        tag: u64,
    },
    /// A length or count exceeds its configured bound.
    LimitExceeded {
        /// Bounded schema field.
        field: &'static str,
        /// Configured maximum value.
        maximum: usize,
    },
    /// A string is not valid UTF-8.
    InvalidUtf8,
    /// Embedded persistent-artifact key is malformed or noncanonical.
    InvalidArtifactKey,
    /// Embedded producer identity is malformed or noncanonical.
    InvalidProducerIdentity,
    /// Content-addressed evidence does not match its encoded digest.
    DigestMismatch {
        /// Content-addressed evidence field.
        field: &'static str,
    },
    /// A record violates canonical order or an identity relationship.
    Noncanonical {
        /// Canonical schema invariant that was violated.
        field: &'static str,
    },
    /// Complete record is followed by bytes not named by the schema.
    TrailingBytes,
}

impl fmt::Display for NativeDiagnosticError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecordTooLarge { actual, maximum } => write!(
                formatter,
                "native diagnostic record has {actual} bytes, maximum is {maximum}"
            ),
            Self::Truncated => formatter.write_str("native diagnostic record is truncated"),
            Self::InvalidMagic => formatter.write_str("invalid native diagnostic magic"),
            Self::UnsupportedEncodingVersion(version) => {
                write!(
                    formatter,
                    "unsupported native diagnostic encoding version {version}"
                )
            }
            Self::UnsupportedSchemaVersion(version) => {
                write!(
                    formatter,
                    "unsupported native diagnostic schema version {version}"
                )
            }
            Self::NonzeroReserved => {
                formatter.write_str("native diagnostic reserved field is nonzero")
            }
            Self::UnknownTag { field, tag } => {
                write!(formatter, "unknown native diagnostic {field} tag {tag}")
            }
            Self::LimitExceeded { field, maximum } => {
                write!(
                    formatter,
                    "native diagnostic {field} exceeds limit {maximum}"
                )
            }
            Self::InvalidUtf8 => formatter.write_str("native diagnostic string is invalid UTF-8"),
            Self::InvalidArtifactKey => {
                formatter.write_str("native diagnostic artifact key is invalid")
            }
            Self::InvalidProducerIdentity => {
                formatter.write_str("native diagnostic producer identity is invalid")
            }
            Self::DigestMismatch { field } => {
                write!(formatter, "native diagnostic {field} digest does not match")
            }
            Self::Noncanonical { field } => {
                write!(formatter, "native diagnostic {field} is not canonical")
            }
            Self::TrailingBytes => {
                formatter.write_str("native diagnostic record has trailing bytes")
            }
        }
    }
}

impl std::error::Error for NativeDiagnosticError {}

impl NativeDiagnosticRecord {
    /// Encode this record into the deterministic native diagnostic format.
    ///
    /// # Errors
    ///
    /// Validates before encoding, so every error describes the record rather
    /// than the encoding. Returns [`NativeDiagnosticError::Noncanonical`]
    /// naming the offending field when a record carries a shape the format
    /// cannot represent canonically -- a definition whose source is not a raw
    /// BEAM identity, an empty symbol, a navigation record inconsistent with
    /// its entry label, or provenance whose backend, product and comparison
    /// artifact do not agree.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, NativeDiagnosticError> {
        self.validate()?;
        let mut output = Vec::new();
        output.extend_from_slice(NATIVE_DIAGNOSTIC_MAGIC);
        put_u32(&mut output, NATIVE_DIAGNOSTIC_ENCODING_VERSION);
        put_u32(&mut output, NATIVE_DIAGNOSTIC_SCHEMA_VERSION);
        put_u32(&mut output, 0);
        match self {
            Self::Definition(record) => {
                put_u8(&mut output, 1);
                put_u24_reserved(&mut output);
                encode_definition(&mut output, record);
            }
            Self::Rejection(record) => {
                put_u8(&mut output, 2);
                put_u24_reserved(&mut output);
                encode_rejection(&mut output, record);
            }
        }
        Ok(output)
    }

    /// Decode one strict native diagnostic record using default bounds.
    ///
    /// # Errors
    ///
    /// Every error [`Self::decode_with_limits`] can return, under
    /// [`NativeDiagnosticDecodeLimits::default`].
    pub fn decode(bytes: &[u8]) -> Result<Self, NativeDiagnosticError> {
        Self::decode_with_limits(bytes, NativeDiagnosticDecodeLimits::default())
    }

    /// Decode one strict native diagnostic record under explicit bounds.
    ///
    /// # Errors
    ///
    /// Fails loud on any shape the format does not describe rather than
    /// decoding what it can. Returns
    /// [`NativeDiagnosticError::RecordTooLarge`] when the input exceeds
    /// `limits`, [`NativeDiagnosticError::InvalidMagic`] when the leading
    /// bytes are not the diagnostic magic,
    /// [`NativeDiagnosticError::UnsupportedEncodingVersion`] and
    /// [`NativeDiagnosticError::UnsupportedSchemaVersion`] for versions this
    /// build does not implement, and
    /// [`NativeDiagnosticError::TrailingBytes`] when bytes remain after a
    /// complete record. Field decoding additionally surfaces `Truncated`,
    /// `NonzeroReserved`, `UnknownTag`, `LimitExceeded`, `InvalidUtf8`,
    /// `InvalidArtifactKey`, `InvalidProducerIdentity` and `DigestMismatch`.
    pub fn decode_with_limits(
        bytes: &[u8],
        limits: NativeDiagnosticDecodeLimits,
    ) -> Result<Self, NativeDiagnosticError> {
        if bytes.len() > limits.max_record_bytes {
            return Err(NativeDiagnosticError::RecordTooLarge {
                actual: bytes.len(),
                maximum: limits.max_record_bytes,
            });
        }
        let mut input = DiagnosticReader::new(bytes, limits);
        if input.take(8)? != NATIVE_DIAGNOSTIC_MAGIC {
            return Err(NativeDiagnosticError::InvalidMagic);
        }
        let encoding = input.u32()?;
        if encoding != NATIVE_DIAGNOSTIC_ENCODING_VERSION {
            return Err(NativeDiagnosticError::UnsupportedEncodingVersion(encoding));
        }
        let schema = input.u32()?;
        if schema != NATIVE_DIAGNOSTIC_SCHEMA_VERSION {
            return Err(NativeDiagnosticError::UnsupportedSchemaVersion(schema));
        }
        input.reserved_u32()?;
        let tag = input.u8()?;
        input.reserved_u24()?;
        let record = match tag {
            1 => Self::Definition(decode_definition(&mut input)?),
            2 => Self::Rejection(decode_rejection(&mut input)?),
            tag => return Err(unknown_tag("record", tag)),
        };
        if !input.is_empty() {
            return Err(NativeDiagnosticError::TrailingBytes);
        }
        record.validate()?;
        Ok(record)
    }

    fn validate(&self) -> Result<(), NativeDiagnosticError> {
        match self {
            Self::Definition(record) => validate_definition(record),
            Self::Rejection(record) => validate_rejection(record),
        }
    }
}

fn validate_definition(record: &NativeDefinitionDiagnostic) -> Result<(), NativeDiagnosticError> {
    let BeamSourceIdentity::RawBeam(raw_beam) = record.definition.shared.source else {
        return Err(noncanonical("definition raw BEAM identity"));
    };
    validate_provenance(
        raw_beam,
        record.backend,
        record.definition.product,
        &record.producer,
        record.comparison_artifact.as_ref(),
    )?;
    validate_navigation(
        record.definition.navigation(),
        Some(record.definition.shared.function.entry_label()),
    )?;
    if record.symbol.is_empty() {
        return Err(noncanonical("definition symbol"));
    }
    match record.definition.product {
        NativeDiagnosticProduct::LiveJit => {
            if record.catalog_entry.is_some()
                || !matches!(
                    record.evidence.placement,
                    NativeCodePlacement::LiveAddress(_)
                )
            {
                return Err(noncanonical("live definition product fields"));
            }
        }
        NativeDiagnosticProduct::StaticArtifact(_) => {
            if !matches!(
                record.evidence.placement,
                NativeCodePlacement::ObjectSection { .. }
            ) {
                return Err(noncanonical("static definition product fields"));
            }
        }
    }
    validate_recipe(record.definition.shared.function, &record.recipe)?;
    if record.sources.is_empty() {
        return Err(noncanonical("source table"));
    }
    for (index, source) in record.sources.iter().enumerate() {
        if source.id.index() != index {
            return Err(noncanonical("source table IDs"));
        }
    }
    let mut available_fact_count = 0;
    for decision in &record.decisions {
        if semantic_source(*semantic_decision_source(decision)) >= record.sources.len() {
            return Err(noncanonical("semantic decision source"));
        }
        match decision {
            NativeSemanticDecision::TypeFactAvailable { fact_id, .. } => {
                if fact_id.index() != available_fact_count {
                    return Err(noncanonical("available type fact IDs"));
                }
                available_fact_count += 1;
            }
            NativeSemanticDecision::TypeFactConsumed { fact_id, .. }
                if fact_id.index() >= available_fact_count =>
            {
                return Err(noncanonical("consumed type fact reference"));
            }
            _ => {}
        }
    }
    validate_evidence(&record.evidence, record.sources.len())
}

fn semantic_decision_source(decision: &NativeSemanticDecision) -> &NativeSourceId {
    match decision {
        NativeSemanticDecision::TypeFactAvailable { source, .. }
        | NativeSemanticDecision::TypeFactConsumed { source, .. }
        | NativeSemanticDecision::Guard { source, .. }
        | NativeSemanticDecision::HelperCall { source, .. }
        | NativeSemanticDecision::Materialization { source, .. }
        | NativeSemanticDecision::Exit { source, .. } => source,
    }
}

fn semantic_source(source: NativeSourceId) -> usize {
    source.index()
}

fn validate_rejection(record: &NativeRejectionDiagnostic) -> Result<(), NativeDiagnosticError> {
    validate_provenance(
        record.raw_beam,
        record.backend,
        record.product,
        &record.producer,
        record.comparison_artifact.as_ref(),
    )?;
    validate_navigation(&record.navigation, Some(record.entry_label))?;
    if record.detail.is_empty() {
        return Err(noncanonical("rejection detail"));
    }
    Ok(())
}

fn validate_provenance(
    raw_beam: RawBeamSha256,
    backend: NativeDiagnosticBackend,
    product: NativeDiagnosticProduct,
    producer: &NativeDiagnosticProducerIdentity,
    comparison: Option<&NativeDiagnosticArtifactKey>,
) -> Result<(), NativeDiagnosticError> {
    if producer.raw_beam() != raw_beam {
        return Err(noncanonical("producer raw BEAM source"));
    }
    let dimensions = producer.dimensions();
    if dimensions.compiler.backend.is_empty() || dimensions.compiler.version.is_empty() {
        return Err(noncanonical("producer compiler identity"));
    }
    if let CpuProfile::HostDetected { detector } = &dimensions.target.cpu_profile
        && detector.is_empty()
    {
        return Err(noncanonical("producer host detector"));
    }
    match backend {
        NativeDiagnosticBackend::Cranelift if dimensions.compiler.backend != "cranelift" => {
            return Err(noncanonical("producer backend"));
        }
        NativeDiagnosticBackend::Cranelift => {}
    }
    if let Some(comparison) = comparison
        && comparison.raw_beam() != raw_beam
    {
        return Err(noncanonical("comparison raw BEAM source"));
    }
    if let NativeDiagnosticProduct::StaticArtifact(artifact) = product {
        let comparison = comparison.ok_or_else(|| noncanonical("static comparison artifact"))?;
        if comparison.digest() != artifact {
            return Err(noncanonical("static comparison digest"));
        }
    }
    Ok(())
}

fn validate_navigation(
    navigation: &[NativeDiagnosticMfa],
    required_entry: Option<u32>,
) -> Result<(), NativeDiagnosticError> {
    if navigation.is_empty()
        || navigation
            .iter()
            .any(|mfa| mfa.module.is_empty() || mfa.function.is_empty())
    {
        return Err(noncanonical("MFA navigation"));
    }
    for pair in navigation.windows(2) {
        let previous = (
            pair[0].entry_label,
            pair[0].module.as_str(),
            pair[0].function.as_str(),
            pair[0].arity,
        );
        let current = (
            pair[1].entry_label,
            pair[1].module.as_str(),
            pair[1].function.as_str(),
            pair[1].arity,
        );
        if previous >= current {
            return Err(noncanonical("MFA navigation order"));
        }
    }
    if let Some(entry) = required_entry
        && !navigation.iter().any(|mfa| mfa.entry_label == entry)
    {
        return Err(noncanonical("MFA navigation entry"));
    }
    Ok(())
}

fn validate_recipe(
    function: NativeFunctionIdentity,
    recipe: &NativeEmissionRecipe,
) -> Result<(), NativeDiagnosticError> {
    match recipe {
        NativeEmissionRecipe::Ordinary { entry_label }
        | NativeEmissionRecipe::ListFilterRemNeZero { entry_label, .. } => {
            if *entry_label != function.entry_label()
                || function.role() != NativeFunctionRole::Entry
            {
                return Err(noncanonical("ordinary recipe identity"));
            }
        }
        NativeEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            ..
        } => {
            validate_members(members, Some(*selected_entry))?;
            if *selected_entry != function.entry_label()
                || !matches!(
                    function.role(),
                    NativeFunctionRole::Entry | NativeFunctionRole::TailBody
                )
            {
                return Err(noncanonical("recursion recipe identity"));
            }
        }
        NativeEmissionRecipe::TailEntryWrapper { body } => {
            if function.role() != NativeFunctionRole::TailEntry
                || body.role() != NativeFunctionRole::TailBody
            {
                return Err(noncanonical("tail wrapper recipe identity"));
            }
        }
        NativeEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            validate_members(members, Some(*selected_entry))?;
            if *selected_entry != function.entry_label()
                || function.role() != NativeFunctionRole::FusedCall
            {
                return Err(noncanonical("fused call recipe identity"));
            }
        }
        NativeEmissionRecipe::FusedSharedBody { members } => {
            validate_members(members, None)?;
            if function.role() != NativeFunctionRole::FusedBody
                || members.first().copied() != Some(function.entry_label())
            {
                return Err(noncanonical("fused body recipe identity"));
            }
        }
        NativeEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            if *entry_label != function.entry_label()
                || function.role() != NativeFunctionRole::FusedEntry
                || body.role() != NativeFunctionRole::FusedBody
            {
                return Err(noncanonical("fused wrapper recipe identity"));
            }
        }
        NativeEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            validate_members(members, Some(*selected_entry))?;
            if *selected_entry != function.entry_label()
                || function.role() != NativeFunctionRole::FusedTail
            {
                return Err(noncanonical("fused tail recipe identity"));
            }
        }
    }
    Ok(())
}

fn validate_members(members: &[u32], selected: Option<u32>) -> Result<(), NativeDiagnosticError> {
    if members.is_empty() || members.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(noncanonical("recipe members"));
    }
    if let Some(selected) = selected
        && members.binary_search(&selected).is_err()
    {
        return Err(noncanonical("recipe selected member"));
    }
    Ok(())
}

fn validate_evidence(
    evidence: &NativeCompilerEvidence,
    source_count: usize,
) -> Result<(), NativeDiagnosticError> {
    if evidence.raw_clif.value.is_empty()
        || evidence.canonical_clif.value.is_empty()
        || evidence.machine_code.value.is_empty()
        || evidence.source_ranges.is_empty()
    {
        return Err(noncanonical("compiler evidence"));
    }
    if evidence.alignment == 0 || !evidence.alignment.is_power_of_two() {
        return Err(noncanonical("machine-code alignment"));
    }
    if evidence.machine_code.value.len() > u32::MAX as usize {
        return Err(noncanonical("machine-code length"));
    }
    match &evidence.placement {
        NativeCodePlacement::LiveAddress(0) => {
            return Err(noncanonical("live code address"));
        }
        NativeCodePlacement::ObjectSection { section, .. } if section.is_empty() => {
            return Err(noncanonical("object section"));
        }
        _ => {}
    }
    let machine_len = evidence.machine_code.value.len() as u32;
    let mut previous_end = 0;
    for range in &evidence.source_ranges {
        if range.start >= range.end
            || range.end > machine_len
            || range.start < previous_end
            || range.source.index() >= source_count
        {
            return Err(noncanonical("machine source ranges"));
        }
        previous_end = range.end;
    }
    let mut previous_offset = None;
    for relocation in &evidence.relocations {
        if relocation.width == 0
            || u64::from(relocation.offset) + u64::from(relocation.width)
                > evidence.machine_code.value.len() as u64
            || previous_offset.is_some_and(|offset| relocation.offset <= offset)
        {
            return Err(noncanonical("relocations"));
        }
        if let NativeDiagnosticRelocationTarget::Symbol(symbol) = &relocation.target
            && symbol.is_empty()
        {
            return Err(noncanonical("relocation symbol"));
        }
        if relocation.backend_kind.is_empty() {
            return Err(noncanonical("relocation backend kind"));
        }
        previous_offset = Some(relocation.offset);
    }
    Ok(())
}

fn noncanonical(field: &'static str) -> NativeDiagnosticError {
    NativeDiagnosticError::Noncanonical { field }
}

fn unknown_tag(field: &'static str, tag: impl Into<u64>) -> NativeDiagnosticError {
    NativeDiagnosticError::UnknownTag {
        field,
        tag: tag.into(),
    }
}

fn encode_definition(output: &mut Vec<u8>, record: &NativeDefinitionDiagnostic) {
    let BeamSourceIdentity::RawBeam(raw) = record.definition.shared.source else {
        unreachable!("validated durable definition has raw BEAM identity")
    };
    output.extend_from_slice(raw.as_bytes());
    encode_function(output, record.definition.shared.function);
    match record.definition.product {
        NativeDiagnosticProduct::LiveJit => put_u8(output, 1),
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            put_u8(output, 2);
            output.extend_from_slice(artifact.as_bytes());
        }
    }
    put_u24_reserved(output);
    encode_navigation(output, record.definition.navigation());
    encode_producer(output, &record.producer);
    encode_optional_artifact(output, record.comparison_artifact.as_ref());
    put_u8(output, record.backend as u8);
    put_u24_reserved(output);
    encode_recipe(output, &record.recipe);
    put_string(output, &record.symbol);
    encode_optional_u32(output, record.catalog_entry);
    put_u64(output, record.sources.len() as u64);
    for source in &record.sources {
        encode_source_site(output, *source);
    }
    put_u64(output, record.decisions.len() as u64);
    for decision in &record.decisions {
        encode_decision(output, decision);
    }
    encode_evidence(output, &record.evidence);
}

fn encode_rejection(output: &mut Vec<u8>, record: &NativeRejectionDiagnostic) {
    output.extend_from_slice(record.raw_beam.as_bytes());
    encode_producer(output, &record.producer);
    encode_optional_artifact(output, record.comparison_artifact.as_ref());
    put_u8(output, record.backend as u8);
    match record.product {
        NativeDiagnosticProduct::LiveJit => put_u8(output, 1),
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            put_u8(output, 2);
            output.extend_from_slice(artifact.as_bytes());
        }
    }
    put_u16(output, 0);
    put_u32(output, record.entry_label);
    encode_navigation(output, &record.navigation);
    put_u8(output, record.phase as u8);
    put_u8(output, record.reason as u8);
    put_u16(output, 0);
    put_string(output, &record.detail);
    match record.source {
        Some(source) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            encode_source_location(output, source);
        }
        None => {
            put_u8(output, 0);
            put_u24_reserved(output);
        }
    }
}

fn encode_navigation(output: &mut Vec<u8>, navigation: &[NativeDiagnosticMfa]) {
    put_u64(output, navigation.len() as u64);
    for mfa in navigation {
        put_string(output, &mfa.module);
        put_string(output, &mfa.function);
        put_u32(output, mfa.arity);
        put_u32(output, mfa.entry_label);
    }
}

fn encode_function(output: &mut Vec<u8>, function: NativeFunctionIdentity) {
    put_u32(output, function.entry_label());
    put_u8(output, function.role().code());
    put_u24_reserved(output);
}

fn encode_artifact_key(output: &mut Vec<u8>, artifact_key: &NativeDiagnosticArtifactKey) {
    put_u64(output, artifact_key.canonical_bytes.len() as u64);
    output.extend_from_slice(&artifact_key.canonical_bytes);
}

fn encode_producer(output: &mut Vec<u8>, producer: &NativeDiagnosticProducerIdentity) {
    put_u64(output, producer.canonical_contract.len() as u64);
    output.extend_from_slice(&producer.canonical_contract);
}

fn encode_optional_artifact(
    output: &mut Vec<u8>,
    artifact_key: Option<&NativeDiagnosticArtifactKey>,
) {
    match artifact_key {
        Some(artifact_key) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            encode_artifact_key(output, artifact_key);
        }
        None => {
            put_u8(output, 0);
            put_u24_reserved(output);
        }
    }
}

fn encode_optional_u32(output: &mut Vec<u8>, value: Option<u32>) {
    match value {
        Some(value) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            put_u32(output, value);
        }
        None => {
            put_u8(output, 0);
            put_u24_reserved(output);
        }
    }
}

fn encode_recipe(output: &mut Vec<u8>, recipe: &NativeEmissionRecipe) {
    match recipe {
        NativeEmissionRecipe::Ordinary { entry_label } => {
            put_u8(output, 1);
            put_u24_reserved(output);
            put_u32(output, *entry_label);
        }
        NativeEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } => {
            put_u8(output, 2);
            put_u24_reserved(output);
            put_u32(output, *entry_label);
            put_u64(output, *cost_pack);
        }
        NativeEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            calling_convention,
        } => {
            put_u8(output, 3);
            put_u8(output, *calling_convention as u8);
            put_u16(output, 0);
            encode_members(output, members);
            put_u32(output, *selected_entry);
        }
        NativeEmissionRecipe::TailEntryWrapper { body } => {
            put_u8(output, 4);
            put_u24_reserved(output);
            encode_function(output, *body);
        }
        NativeEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            put_u8(output, 5);
            put_u24_reserved(output);
            encode_members(output, members);
            put_u32(output, *selected_entry);
        }
        NativeEmissionRecipe::FusedSharedBody { members } => {
            put_u8(output, 6);
            put_u24_reserved(output);
            encode_members(output, members);
        }
        NativeEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            put_u8(output, 7);
            put_u24_reserved(output);
            put_u32(output, *entry_label);
            encode_function(output, *body);
        }
        NativeEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            put_u8(output, 8);
            put_u24_reserved(output);
            encode_members(output, members);
            put_u32(output, *selected_entry);
        }
    }
}

fn encode_members(output: &mut Vec<u8>, members: &[u32]) {
    put_u64(output, members.len() as u64);
    for member in members {
        put_u32(output, *member);
    }
}

fn encode_source_site(output: &mut Vec<u8>, site: NativeSourceSite) {
    put_u32(output, site.id.cranelift_bits());
    encode_source_location(output, site.origin);
}

fn encode_source_location(output: &mut Vec<u8>, location: NativeSourceLocation) {
    match location {
        NativeSourceLocation::BeamInstruction { offset } => {
            put_u8(output, 1);
            put_u24_reserved(output);
            put_u64(output, offset);
        }
        NativeSourceLocation::Synthetic {
            kind,
            nearest_beam_offset,
        } => {
            put_u8(output, 2);
            put_u8(output, kind as u8);
            put_u16(output, 0);
            match nearest_beam_offset {
                Some(offset) => {
                    put_u8(output, 1);
                    put_u56_reserved(output);
                    put_u64(output, offset);
                }
                None => {
                    put_u8(output, 0);
                    put_u56_reserved(output);
                }
            }
        }
    }
}

fn encode_decision(output: &mut Vec<u8>, decision: &NativeSemanticDecision) {
    match decision {
        NativeSemanticDecision::TypeFactAvailable {
            fact_id,
            source,
            value,
            fact,
        } => {
            put_u8(output, 1);
            put_u8(output, *fact as u8);
            put_u16(output, 0);
            put_u32(output, fact_id.index() as u32);
            put_u32(output, source.cranelift_bits());
            encode_value(output, *value);
        }
        NativeSemanticDecision::TypeFactConsumed { fact_id, source } => {
            put_u8(output, 2);
            put_u24_reserved(output);
            put_u32(output, source.cranelift_bits());
            put_u32(output, fact_id.index() as u32);
        }
        NativeSemanticDecision::Guard {
            source,
            kind,
            disposition,
        } => {
            put_u8(output, 3);
            put_u8(output, *kind as u8);
            put_u8(output, *disposition as u8);
            put_u8(output, 0);
            put_u32(output, source.cranelift_bits());
        }
        NativeSemanticDecision::HelperCall { source, helper } => {
            put_u8(output, 4);
            put_u24_reserved(output);
            put_u32(output, source.cranelift_bits());
            put_u32(output, helper.ordinal().get());
        }
        NativeSemanticDecision::Materialization {
            source,
            kind,
            ordinal,
        } => {
            put_u8(output, 5);
            put_u8(output, *kind as u8);
            put_u16(output, 0);
            put_u32(output, source.cranelift_bits());
            put_u32(output, *ordinal);
        }
        NativeSemanticDecision::Exit { source, kind } => {
            put_u8(output, 6);
            put_u8(output, *kind as u8);
            put_u16(output, 0);
            put_u32(output, source.cranelift_bits());
        }
    }
}

fn encode_value(output: &mut Vec<u8>, value: NativeDiagnosticValue) {
    match value {
        NativeDiagnosticValue::X(index) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            put_u32(output, index);
        }
        NativeDiagnosticValue::Y(index) => {
            put_u8(output, 2);
            put_u24_reserved(output);
            put_u32(output, index);
        }
        NativeDiagnosticValue::Temporary(index) => {
            put_u8(output, 3);
            put_u24_reserved(output);
            put_u32(output, index);
        }
        NativeDiagnosticValue::Result => {
            put_u8(output, 4);
            put_u24_reserved(output);
        }
    }
}

fn encode_evidence(output: &mut Vec<u8>, evidence: &NativeCompilerEvidence) {
    encode_text(output, &evidence.raw_clif);
    encode_text(output, &evidence.canonical_clif);
    match &evidence.vcode {
        Some(vcode) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            encode_text(output, vcode);
        }
        None => {
            put_u8(output, 0);
            put_u24_reserved(output);
        }
    }
    encode_bytes(output, &evidence.machine_code);
    match &evidence.placement {
        NativeCodePlacement::LiveAddress(address) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            put_u64(output, *address);
        }
        NativeCodePlacement::ObjectSection { section, offset } => {
            put_u8(output, 2);
            put_u24_reserved(output);
            put_string(output, section);
            put_u64(output, *offset);
        }
    }
    put_u64(output, evidence.source_ranges.len() as u64);
    for range in &evidence.source_ranges {
        put_u32(output, range.start);
        put_u32(output, range.end);
        put_u32(output, range.source.cranelift_bits());
    }
    put_u32(output, evidence.frame_to_fp_offset);
    put_u32(output, evidence.alignment);
    put_u64(output, evidence.relocations.len() as u64);
    for relocation in &evidence.relocations {
        put_u32(output, relocation.offset);
        put_u8(output, relocation.width);
        put_u8(output, relocation.kind as u8);
        put_u16(output, 0);
        put_string(output, &relocation.backend_kind);
        encode_relocation_target(output, &relocation.target);
        put_i64(output, relocation.addend);
    }
}

fn encode_relocation_target(output: &mut Vec<u8>, target: &NativeDiagnosticRelocationTarget) {
    match target {
        NativeDiagnosticRelocationTarget::Definition(function) => {
            put_u8(output, 1);
            put_u24_reserved(output);
            encode_function(output, *function);
        }
        NativeDiagnosticRelocationTarget::Helper(helper) => {
            put_u8(output, 2);
            put_u24_reserved(output);
            put_u32(output, helper.ordinal().get());
        }
        NativeDiagnosticRelocationTarget::Symbol(symbol) => {
            put_u8(output, 3);
            put_u24_reserved(output);
            put_string(output, symbol);
        }
    }
}

fn encode_text(output: &mut Vec<u8>, text: &NativeDiagnosticText) {
    put_string(output, &text.value);
    output.extend_from_slice(text.sha256.as_bytes());
}

fn encode_bytes(output: &mut Vec<u8>, bytes: &NativeDiagnosticBytes) {
    put_u64(output, bytes.value.len() as u64);
    output.extend_from_slice(&bytes.value);
    output.extend_from_slice(bytes.sha256.as_bytes());
}

fn put_string(output: &mut Vec<u8>, value: &str) {
    put_u64(output, value.len() as u64);
    output.extend_from_slice(value.as_bytes());
}

fn put_u8(output: &mut Vec<u8>, value: u8) {
    output.push(value);
}

fn put_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(output: &mut Vec<u8>, value: u64) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn put_i64(output: &mut Vec<u8>, value: i64) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn put_u24_reserved(output: &mut Vec<u8>) {
    output.extend_from_slice(&[0; 3]);
}

fn put_u56_reserved(output: &mut Vec<u8>) {
    output.extend_from_slice(&[0; 7]);
}

fn decode_definition(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDefinitionDiagnostic, NativeDiagnosticError> {
    let raw = RawBeamSha256::new(input.array32()?);
    let function = decode_function(input)?;
    let product = match input.u8()? {
        1 => NativeDiagnosticProduct::LiveJit,
        2 => NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new(input.array32()?)),
        tag => return Err(unknown_tag("product", tag)),
    };
    input.reserved_u24()?;
    let navigation = decode_navigation(input)?;
    let definition = match product {
        NativeDiagnosticProduct::LiveJit => NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw),
            function,
            navigation,
        ),
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            NativeDiagnosticDefinition::static_artifact(raw, artifact, function, navigation)
        }
    };
    let producer = decode_producer(input)?;
    let comparison_artifact = decode_optional_artifact(input)?;
    let backend = decode_backend(input.u8()?)?;
    input.reserved_u24()?;
    let recipe = decode_recipe(input)?;
    let symbol = input.string("symbol")?;
    let catalog_entry = decode_optional_u32(input)?;
    let source_count = input.count("sources", input.limits.max_source_entries)?;
    let mut sources = Vec::new();
    for _ in 0..source_count {
        sources.push(decode_source_site(input)?);
    }
    let decision_count = input.count("decisions", input.limits.max_decisions)?;
    let mut decisions = Vec::new();
    for _ in 0..decision_count {
        decisions.push(decode_decision(input)?);
    }
    let evidence = decode_evidence(input)?;
    Ok(NativeDefinitionDiagnostic {
        definition,
        producer,
        comparison_artifact,
        backend,
        recipe,
        symbol,
        catalog_entry,
        sources,
        decisions,
        evidence: Box::new(evidence),
    })
}

fn decode_rejection(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeRejectionDiagnostic, NativeDiagnosticError> {
    let raw_beam = RawBeamSha256::new(input.array32()?);
    let producer = decode_producer(input)?;
    let comparison_artifact = decode_optional_artifact(input)?;
    let backend = decode_backend(input.u8()?)?;
    let product = match input.u8()? {
        1 => NativeDiagnosticProduct::LiveJit,
        2 => NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new(input.array32()?)),
        tag => return Err(unknown_tag("product", tag)),
    };
    input.reserved_u16()?;
    let entry_label = input.u32()?;
    let navigation = decode_navigation(input)?;
    let phase = decode_rejection_phase(input.u8()?)?;
    let reason = decode_rejection_reason(input.u8()?)?;
    input.reserved_u16()?;
    let detail = input.string("rejection detail")?;
    let source = match input.u8()? {
        0 => {
            input.reserved_u24()?;
            None
        }
        1 => {
            input.reserved_u24()?;
            Some(decode_source_location(input)?)
        }
        tag => return Err(unknown_tag("rejection source option", tag)),
    };
    Ok(NativeRejectionDiagnostic {
        raw_beam,
        producer,
        comparison_artifact,
        backend,
        product,
        entry_label,
        navigation,
        phase,
        reason,
        detail,
        source,
    })
}

fn decode_navigation(
    input: &mut DiagnosticReader<'_>,
) -> Result<Vec<NativeDiagnosticMfa>, NativeDiagnosticError> {
    let count = input.count("navigation", input.limits.max_navigation_entries)?;
    let mut navigation = Vec::new();
    for _ in 0..count {
        navigation.push(NativeDiagnosticMfa::new(
            input.string("module")?,
            input.string("function")?,
            input.u32()?,
            input.u32()?,
        ));
    }
    Ok(navigation)
}

fn decode_backend(tag: u8) -> Result<NativeDiagnosticBackend, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeDiagnosticBackend::Cranelift),
        tag => Err(unknown_tag("backend", tag)),
    }
}

fn decode_function(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeFunctionIdentity, NativeDiagnosticError> {
    let entry_label = input.u32()?;
    let role = decode_role(input.u8()?)?;
    input.reserved_u24()?;
    Ok(NativeFunctionIdentity::new(entry_label, role))
}

fn decode_role(tag: u8) -> Result<NativeFunctionRole, NativeDiagnosticError> {
    NativeFunctionRole::from_code(tag).ok_or_else(|| unknown_tag("function role", tag))
}

fn decode_artifact_key(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticArtifactKey, NativeDiagnosticError> {
    let len = input.count("artifact key", input.limits.max_artifact_key_bytes)?;
    NativeDiagnosticArtifactKey::decode(input.take(len)?.to_vec())
}

fn decode_producer(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticProducerIdentity, NativeDiagnosticError> {
    let len = input.count("producer identity", input.limits.max_artifact_key_bytes)?;
    NativeDiagnosticProducerIdentity::decode(input.take(len)?.to_vec())
}

fn decode_optional_artifact(
    input: &mut DiagnosticReader<'_>,
) -> Result<Option<NativeDiagnosticArtifactKey>, NativeDiagnosticError> {
    match input.u8()? {
        0 => {
            input.reserved_u24()?;
            Ok(None)
        }
        1 => {
            input.reserved_u24()?;
            Ok(Some(decode_artifact_key(input)?))
        }
        tag => Err(unknown_tag("comparison artifact option", tag)),
    }
}

fn decode_optional_u32(
    input: &mut DiagnosticReader<'_>,
) -> Result<Option<u32>, NativeDiagnosticError> {
    match input.u8()? {
        0 => {
            input.reserved_u24()?;
            Ok(None)
        }
        1 => {
            input.reserved_u24()?;
            Ok(Some(input.u32()?))
        }
        tag => Err(unknown_tag("integer option", tag)),
    }
}

fn decode_recipe(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeEmissionRecipe, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::Ordinary {
                entry_label: input.u32()?,
            })
        }
        2 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::ListFilterRemNeZero {
                entry_label: input.u32()?,
                cost_pack: input.u64()?,
            })
        }
        3 => {
            let calling_convention = decode_calling_convention(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeEmissionRecipe::RecursionBody {
                members: decode_members(input)?,
                selected_entry: input.u32()?,
                calling_convention,
            })
        }
        4 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::TailEntryWrapper {
                body: decode_function(input)?,
            })
        }
        5 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedCall {
                members: decode_members(input)?,
                selected_entry: input.u32()?,
            })
        }
        6 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedSharedBody {
                members: decode_members(input)?,
            })
        }
        7 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedEntryWrapper {
                entry_label: input.u32()?,
                body: decode_function(input)?,
            })
        }
        8 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedTail {
                members: decode_members(input)?,
                selected_entry: input.u32()?,
            })
        }
        tag => Err(unknown_tag("recipe", tag)),
    }
}

fn decode_calling_convention(
    tag: u8,
) -> Result<NativeDiagnosticCallingConvention, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeDiagnosticCallingConvention::SystemV),
        2 => Ok(NativeDiagnosticCallingConvention::Tail),
        tag => Err(unknown_tag("calling convention", tag)),
    }
}

fn decode_members(input: &mut DiagnosticReader<'_>) -> Result<Vec<u32>, NativeDiagnosticError> {
    let count = input.count("recipe members", input.limits.max_recipe_members)?;
    let mut members = Vec::new();
    for _ in 0..count {
        members.push(input.u32()?);
    }
    Ok(members)
}

fn decode_source_site(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSourceSite, NativeDiagnosticError> {
    let id = NativeSourceId::from_cranelift_bits(input.u32()?)
        .ok_or_else(|| noncanonical("reserved source ID"))?;
    Ok(NativeSourceSite::new(id, decode_source_location(input)?))
}

fn decode_source_location(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSourceLocation, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeSourceLocation::BeamInstruction {
                offset: input.u64()?,
            })
        }
        2 => {
            let kind = decode_synthetic_source(input.u8()?)?;
            input.reserved_u16()?;
            let nearest_beam_offset = match input.u8()? {
                0 => {
                    input.reserved_u56()?;
                    None
                }
                1 => {
                    input.reserved_u56()?;
                    Some(input.u64()?)
                }
                tag => return Err(unknown_tag("source offset option", tag)),
            };
            Ok(NativeSourceLocation::Synthetic {
                kind,
                nearest_beam_offset,
            })
        }
        tag => Err(unknown_tag("source location", tag)),
    }
}

fn decode_synthetic_source(tag: u8) -> Result<SyntheticSourceKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(SyntheticSourceKind::EntrySetup),
        2 => Ok(SyntheticSourceKind::WrapperSetup),
        3 => Ok(SyntheticSourceKind::Prologue),
        4 => Ok(SyntheticSourceKind::Epilogue),
        5 => Ok(SyntheticSourceKind::Guard),
        6 => Ok(SyntheticSourceKind::Reduction),
        7 => Ok(SyntheticSourceKind::Yield),
        8 => Ok(SyntheticSourceKind::Error),
        9 => Ok(SyntheticSourceKind::Deopt),
        10 => Ok(SyntheticSourceKind::Material),
        11 => Ok(SyntheticSourceKind::LocalContext),
        tag => Err(unknown_tag("synthetic source", tag)),
    }
}

fn decode_decision(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSemanticDecision, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            let fact = decode_type_fact(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeSemanticDecision::TypeFactAvailable {
                fact_id: decode_type_fact_id(input)?,
                source: decode_source_id(input)?,
                value: decode_value(input)?,
                fact,
            })
        }
        2 => {
            input.reserved_u24()?;
            Ok(NativeSemanticDecision::TypeFactConsumed {
                source: decode_source_id(input)?,
                fact_id: decode_type_fact_id(input)?,
            })
        }
        3 => {
            let kind = decode_guard_kind(input.u8()?)?;
            let disposition = decode_guard_disposition(input.u8()?)?;
            input.reserved_u8()?;
            Ok(NativeSemanticDecision::Guard {
                source: decode_source_id(input)?,
                kind,
                disposition,
            })
        }
        4 => {
            input.reserved_u24()?;
            let source = decode_source_id(input)?;
            let ordinal = HelperOrdinal::new(input.u32()?);
            let helper = NativeHelper::try_from(ordinal)
                .map_err(|_| unknown_tag("helper ordinal", ordinal.get()))?;
            Ok(NativeSemanticDecision::HelperCall { source, helper })
        }
        5 => {
            let kind = decode_material_kind(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeSemanticDecision::Materialization {
                source: decode_source_id(input)?,
                kind,
                ordinal: input.u32()?,
            })
        }
        6 => {
            let kind = decode_exit_kind(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeSemanticDecision::Exit {
                source: decode_source_id(input)?,
                kind,
            })
        }
        tag => Err(unknown_tag("semantic decision", tag)),
    }
}

fn decode_source_id(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSourceId, NativeDiagnosticError> {
    NativeSourceId::from_cranelift_bits(input.u32()?)
        .ok_or_else(|| noncanonical("reserved source ID"))
}

fn decode_type_fact_id(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeTypeFactId, NativeDiagnosticError> {
    NativeTypeFactId::from_index(input.u32()? as usize)
        .ok_or_else(|| noncanonical("reserved type fact ID"))
}

fn decode_value(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticValue, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::X(input.u32()?))
        }
        2 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::Y(input.u32()?))
        }
        3 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::Temporary(input.u32()?))
        }
        4 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::Result)
        }
        tag => Err(unknown_tag("diagnostic value", tag)),
    }
}

fn decode_type_fact(tag: u8) -> Result<NativeTypeFact, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeTypeFact::Atom),
        2 => Ok(NativeTypeFact::Boolean),
        3 => Ok(NativeTypeFact::Integer),
        4 => Ok(NativeTypeFact::SmallInteger),
        5 => Ok(NativeTypeFact::NonZeroInteger),
        6 => Ok(NativeTypeFact::Float),
        7 => Ok(NativeTypeFact::Number),
        8 => Ok(NativeTypeFact::List),
        9 => Ok(NativeTypeFact::NonEmptyList),
        10 => Ok(NativeTypeFact::Tuple),
        11 => Ok(NativeTypeFact::Map),
        12 => Ok(NativeTypeFact::Bitstring),
        13 => Ok(NativeTypeFact::Binary),
        tag => Err(unknown_tag("type fact", tag)),
    }
}

fn decode_guard_kind(tag: u8) -> Result<NativeGuardKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeGuardKind::Type),
        2 => Ok(NativeGuardKind::SmallInteger),
        3 => Ok(NativeGuardKind::Overflow),
        4 => Ok(NativeGuardKind::NonZero),
        5 => Ok(NativeGuardKind::Bounds),
        6 => Ok(NativeGuardKind::Shape),
        tag => Err(unknown_tag("guard kind", tag)),
    }
}

fn decode_guard_disposition(tag: u8) -> Result<NativeGuardDisposition, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeGuardDisposition::Emitted),
        2 => Ok(NativeGuardDisposition::Elided),
        tag => Err(unknown_tag("guard disposition", tag)),
    }
}

fn decode_material_kind(tag: u8) -> Result<ArtifactMaterialKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(ArtifactMaterialKind::LiteralEtf),
        2 => Ok(ArtifactMaterialKind::SelectCases),
        3 => Ok(ArtifactMaterialKind::OperandEncoding),
        4 => Ok(ArtifactMaterialKind::BitSyntaxCommands),
        5 => Ok(ArtifactMaterialKind::ModuleValueCoordinate),
        6 => Ok(ArtifactMaterialKind::ModuleSelectCases),
        tag => Err(unknown_tag("material kind", tag)),
    }
}

fn decode_exit_kind(tag: u8) -> Result<NativeExitKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeExitKind::Return),
        2 => Ok(NativeExitKind::Reduction),
        3 => Ok(NativeExitKind::Yield),
        4 => Ok(NativeExitKind::Error),
        5 => Ok(NativeExitKind::Deopt),
        tag => Err(unknown_tag("exit kind", tag)),
    }
}

fn decode_evidence(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeCompilerEvidence, NativeDiagnosticError> {
    let raw_clif = decode_text(input, "raw CLIF")?;
    let canonical_clif = decode_text(input, "canonical CLIF")?;
    let vcode = match input.u8()? {
        0 => {
            input.reserved_u24()?;
            None
        }
        1 => {
            input.reserved_u24()?;
            Some(decode_text(input, "VCode")?)
        }
        tag => return Err(unknown_tag("VCode option", tag)),
    };
    let machine_code = decode_bytes(input, "machine code", input.limits.max_machine_code_bytes)?;
    let placement = match input.u8()? {
        1 => {
            input.reserved_u24()?;
            NativeCodePlacement::LiveAddress(input.u64()?)
        }
        2 => {
            input.reserved_u24()?;
            NativeCodePlacement::ObjectSection {
                section: input.string("object section")?,
                offset: input.u64()?,
            }
        }
        tag => return Err(unknown_tag("code placement", tag)),
    };
    let range_count = input.count("source ranges", input.limits.max_source_ranges)?;
    let mut source_ranges = Vec::new();
    for _ in 0..range_count {
        source_ranges.push(NativeMachineSourceRange {
            start: input.u32()?,
            end: input.u32()?,
            source: decode_source_id(input)?,
        });
    }
    let frame_to_fp_offset = input.u32()?;
    let alignment = input.u32()?;
    let relocation_count = input.count("relocations", input.limits.max_relocations)?;
    let mut relocations = Vec::new();
    for _ in 0..relocation_count {
        let offset = input.u32()?;
        let width = input.u8()?;
        let kind = decode_relocation_kind(input.u8()?)?;
        input.reserved_u16()?;
        let backend_kind = input.string("relocation backend kind")?;
        let target = decode_relocation_target(input)?;
        let addend = input.i64()?;
        relocations.push(NativeDiagnosticRelocation {
            offset,
            width,
            kind,
            backend_kind,
            target,
            addend,
        });
    }
    Ok(NativeCompilerEvidence {
        raw_clif,
        canonical_clif,
        vcode,
        machine_code,
        placement,
        source_ranges,
        frame_to_fp_offset,
        alignment,
        relocations,
    })
}

fn decode_relocation_kind(
    tag: u8,
) -> Result<NativeDiagnosticRelocationKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeDiagnosticRelocationKind::Call),
        2 => Ok(NativeDiagnosticRelocationKind::Absolute),
        3 => Ok(NativeDiagnosticRelocationKind::PcRelative),
        4 => Ok(NativeDiagnosticRelocationKind::GotRelative),
        tag => Err(unknown_tag("relocation kind", tag)),
    }
}

fn decode_relocation_target(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticRelocationTarget, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticRelocationTarget::Definition(
                decode_function(input)?,
            ))
        }
        2 => {
            input.reserved_u24()?;
            let ordinal = HelperOrdinal::new(input.u32()?);
            let helper = NativeHelper::try_from(ordinal)
                .map_err(|_| unknown_tag("helper ordinal", ordinal.get()))?;
            Ok(NativeDiagnosticRelocationTarget::Helper(helper))
        }
        3 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticRelocationTarget::Symbol(
                input.string("relocation symbol")?,
            ))
        }
        tag => Err(unknown_tag("relocation target", tag)),
    }
}

fn decode_text(
    input: &mut DiagnosticReader<'_>,
    field: &'static str,
) -> Result<NativeDiagnosticText, NativeDiagnosticError> {
    let value = input.string(field)?;
    let encoded_digest = input.array32()?;
    let text = NativeDiagnosticText::new(value);
    if text.sha256.as_bytes() != &encoded_digest {
        return Err(NativeDiagnosticError::DigestMismatch { field });
    }
    Ok(text)
}

fn decode_bytes(
    input: &mut DiagnosticReader<'_>,
    field: &'static str,
    maximum: usize,
) -> Result<NativeDiagnosticBytes, NativeDiagnosticError> {
    let len = input.count(field, maximum)?;
    let value = input.take(len)?.to_vec();
    let encoded_digest = input.array32()?;
    let bytes = NativeDiagnosticBytes::new(value);
    if bytes.sha256.as_bytes() != &encoded_digest {
        return Err(NativeDiagnosticError::DigestMismatch { field });
    }
    Ok(bytes)
}

fn decode_rejection_phase(tag: u8) -> Result<NativeRejectionPhase, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeRejectionPhase::Admission),
        2 => Ok(NativeRejectionPhase::Planning),
        3 => Ok(NativeRejectionPhase::Lowering),
        4 => Ok(NativeRejectionPhase::Verification),
        5 => Ok(NativeRejectionPhase::Definition),
        6 => Ok(NativeRejectionPhase::Compilation),
        7 => Ok(NativeRejectionPhase::Finalization),
        tag => Err(unknown_tag("rejection phase", tag)),
    }
}

fn decode_rejection_reason(tag: u8) -> Result<NativeRejectionReason, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeRejectionReason::UnsupportedOpcode),
        2 => Ok(NativeRejectionReason::UnsupportedShape),
        3 => Ok(NativeRejectionReason::MissingTypeFact),
        4 => Ok(NativeRejectionReason::InvalidTypeFact),
        5 => Ok(NativeRejectionReason::UnavailableHelper),
        6 => Ok(NativeRejectionReason::UnsupportedTarget),
        7 => Ok(NativeRejectionReason::BackendFailure),
        8 => Ok(NativeRejectionReason::VerificationFailure),
        9 => Ok(NativeRejectionReason::ResourceLimit),
        tag => Err(unknown_tag("rejection reason", tag)),
    }
}

struct DiagnosticReader<'a> {
    bytes: &'a [u8],
    position: usize,
    limits: NativeDiagnosticDecodeLimits,
}

impl<'a> DiagnosticReader<'a> {
    fn new(bytes: &'a [u8], limits: NativeDiagnosticDecodeLimits) -> Self {
        Self {
            bytes,
            position: 0,
            limits,
        }
    }

    fn is_empty(&self) -> bool {
        self.position == self.bytes.len()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], NativeDiagnosticError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(NativeDiagnosticError::Truncated)?;
        let value = self
            .bytes
            .get(self.position..end)
            .ok_or(NativeDiagnosticError::Truncated)?;
        self.position = end;
        Ok(value)
    }

    fn u8(&mut self) -> Result<u8, NativeDiagnosticError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, NativeDiagnosticError> {
        let mut bytes = [0; 2];
        bytes.copy_from_slice(self.take(2)?);
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, NativeDiagnosticError> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, NativeDiagnosticError> {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(bytes))
    }

    fn i64(&mut self) -> Result<i64, NativeDiagnosticError> {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(self.take(8)?);
        Ok(i64::from_le_bytes(bytes))
    }

    fn array32(&mut self) -> Result<[u8; 32], NativeDiagnosticError> {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(self.take(32)?);
        Ok(bytes)
    }

    fn count(
        &mut self,
        field: &'static str,
        maximum: usize,
    ) -> Result<usize, NativeDiagnosticError> {
        let value = self.u64()?;
        let value = usize::try_from(value)
            .map_err(|_| NativeDiagnosticError::LimitExceeded { field, maximum })?;
        if value > maximum {
            return Err(NativeDiagnosticError::LimitExceeded { field, maximum });
        }
        Ok(value)
    }

    fn string(&mut self, field: &'static str) -> Result<String, NativeDiagnosticError> {
        let len = self.count(field, self.limits.max_string_bytes)?;
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| NativeDiagnosticError::InvalidUtf8)
    }

    fn reserved_u8(&mut self) -> Result<(), NativeDiagnosticError> {
        if self.u8()? != 0 {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u16(&mut self) -> Result<(), NativeDiagnosticError> {
        if self.u16()? != 0 {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u24(&mut self) -> Result<(), NativeDiagnosticError> {
        if self.take(3)? != [0; 3] {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u32(&mut self) -> Result<(), NativeDiagnosticError> {
        if self.u32()? != 0 {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u56(&mut self) -> Result<(), NativeDiagnosticError> {
        if self.take(7)? != [0; 7] {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn portable_module_material_tags_decode() {
        assert_eq!(
            super::decode_material_kind(5),
            Ok(super::ArtifactMaterialKind::ModuleValueCoordinate)
        );
        assert_eq!(
            super::decode_material_kind(6),
            Ok(super::ArtifactMaterialKind::ModuleSelectCases)
        );
    }

    use std::collections::{BTreeMap, BTreeSet};

    use crate::{
        ArtifactDimensions, ArtifactKeyDigest, ArtifactSchemaVersions, CodegenPolicy,
        CompilerIdentity, CpuProfile, Fingerprint, NativeExecutionProduct, NativeFunctionIdentity,
        NativeFunctionRole, NativeHelper, PersistentArtifactKey, RuntimeIdentity, TargetSpec,
        helper_abi_fingerprint,
    };
    use dreamvm_loader::RawBeamSha256;

    use super::*;

    fn diagnostic_dimensions(live: bool) -> ArtifactDimensions {
        let mut codegen = CodegenPolicy::initial_static_object();
        if live {
            codegen.optimization_level = "none".to_owned();
            codegen.relocation_model = "jit-non-pic".to_owned();
            codegen.preserve_frame_pointers = true;
            codegen.unwind = true;
            codegen.per_function_sections = false;
            codegen.use_colocated_libcalls = false;
        }
        let mut target = TargetSpec::baseline_x86_64_linux();
        if live {
            target.cpu_profile = CpuProfile::HostDetected {
                detector: "cranelift-native".to_owned(),
            };
            target
                .isa_flags
                .insert("has_sse2".to_owned(), "true".to_owned());
        }
        ArtifactDimensions {
            product: NativeExecutionProduct::LegacyOwningAbi12,
            schemas: ArtifactSchemaVersions::new(1, 3, 1, 2, 4, 2, 3, 1),
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: "0.133.1".to_owned(),
                shared_flags: BTreeMap::from([
                    (
                        "is_pic".to_owned(),
                        if live { "false" } else { "true" }.to_owned(),
                    ),
                    (
                        "opt_level".to_owned(),
                        if live { "none" } else { "speed" }.to_owned(),
                    ),
                ]),
            },
            target,
            codegen,
            runtime: RuntimeIdentity {
                otp_release: "29.0".to_owned(),
                runtime_profile: "release".to_owned(),
                runtime_archives: BTreeMap::from([(
                    "dreamvm-runtime".to_owned(),
                    Fingerprint::new([0x91; 32]),
                )]),
                features: BTreeSet::from(["unsafe-jit".to_owned()]),
                capabilities: BTreeSet::from(["native-aot-v1".to_owned()]),
                helper_abi: helper_abi_fingerprint(),
                bif_abi: Fingerprint::new([0x92; 32]),
            },
        }
    }

    fn diagnostic_artifact_key(raw: RawBeamSha256) -> NativeDiagnosticArtifactKey {
        let persistent = PersistentArtifactKey::try_new(
            BeamSourceIdentity::RawBeam(raw),
            diagnostic_dimensions(false),
        )
        .unwrap();
        NativeDiagnosticArtifactKey::new(&persistent)
    }

    fn diagnostic_producer(raw: RawBeamSha256, live: bool) -> NativeDiagnosticProducerIdentity {
        let mut dimensions = diagnostic_dimensions(live);
        dimensions
            .compiler
            .shared_flags
            .insert("effective_enable_verifier".to_owned(), "true".to_owned());
        NativeDiagnosticProducerIdentity::new(raw, dimensions).unwrap()
    }

    #[test]
    fn every_encodable_function_role_decodes() {
        for code in 0..=u8::MAX {
            if let Some(role) = NativeFunctionRole::from_code(code) {
                assert_eq!(role.code(), code);
                assert_eq!(decode_role(code), Ok(role));
            } else {
                assert!(decode_role(code).is_err());
            }
        }
    }

    #[test]
    fn producer_identity_rejects_selected_product_dimensions_with_a_typed_error() {
        let mut dimensions = diagnostic_dimensions(false);
        dimensions.product = NativeExecutionProduct::ExecutionWordIntegerAbi20;
        assert_eq!(
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap_err(),
            PersistentArtifactError::RequiredProductFingerprints
        );
    }

    #[test]
    fn matched_raw_definition_has_one_shared_identity_across_products() {
        let raw = RawBeamSha256::new([0x11; 32]);
        let function = NativeFunctionIdentity::new(7, NativeFunctionRole::FusedEntry);
        let navigation = vec![NativeDiagnosticMfa::new("probe", "run", 2, 7)];
        let jit = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw),
            function,
            navigation.clone(),
        );
        let aot = NativeDiagnosticDefinition::static_artifact(
            raw,
            ArtifactKeyDigest::new([0x22; 32]),
            function,
            navigation,
        );

        assert_eq!(jit.shared(), aot.shared());
        assert!(jit.shared().is_durable());
        assert_eq!(jit.product(), NativeDiagnosticProduct::LiveJit);
        assert!(matches!(
            aot.product(),
            NativeDiagnosticProduct::StaticArtifact(_)
        ));
    }

    #[test]
    fn synthetic_live_definition_is_explicitly_not_durable() {
        let definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::Synthetic,
            NativeFunctionIdentity::new(3, NativeFunctionRole::Entry),
            vec![NativeDiagnosticMfa::new("probe", "synthetic", 0, 3)],
        );

        assert!(!definition.shared().is_durable());
    }

    #[test]
    fn source_ids_resolve_beam_and_synthetic_origins_through_a_table() {
        let beam_id = NativeSourceId::from_index(0).unwrap();
        let synthetic_id = NativeSourceId::from_index(1).unwrap();
        let sites = [
            NativeSourceSite::new(
                beam_id,
                NativeSourceLocation::BeamInstruction { offset: 42 },
            ),
            NativeSourceSite::new(
                synthetic_id,
                NativeSourceLocation::Synthetic {
                    kind: SyntheticSourceKind::Deopt,
                    nearest_beam_offset: Some(42),
                },
            ),
        ];

        assert_eq!(
            NativeSourceId::from_cranelift_bits(beam_id.cranelift_bits()),
            Some(beam_id)
        );
        assert_eq!(sites[beam_id.index()].id(), beam_id);
        assert_eq!(
            sites[synthetic_id.index()].origin(),
            NativeSourceLocation::Synthetic {
                kind: SyntheticSourceKind::Deopt,
                nearest_beam_offset: Some(42),
            }
        );
        assert_eq!(NativeSourceId::from_index(u32::MAX as usize), None);
        assert_eq!(NativeSourceId::from_cranelift_bits(u32::MAX), None);
    }

    fn definition_record(product: NativeDiagnosticProduct) -> NativeDiagnosticRecord {
        let raw = RawBeamSha256::new([0x11; 32]);
        let artifact_key = diagnostic_artifact_key(raw);
        let function = NativeFunctionIdentity::new(7, NativeFunctionRole::Entry);
        let navigation = vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)];
        let (definition, catalog_entry, placement) = match product {
            NativeDiagnosticProduct::LiveJit => (
                NativeDiagnosticDefinition::live_jit(
                    BeamSourceIdentity::RawBeam(raw),
                    function,
                    navigation,
                ),
                None,
                NativeCodePlacement::LiveAddress(0x1234_5000),
            ),
            NativeDiagnosticProduct::StaticArtifact(_) => (
                NativeDiagnosticDefinition::static_artifact(
                    raw,
                    artifact_key.digest(),
                    function,
                    navigation,
                ),
                Some(3),
                NativeCodePlacement::ObjectSection {
                    section: ".text.dream_probe_run".to_owned(),
                    offset: 64,
                },
            ),
        };
        let beam = NativeSourceId::from_index(0).unwrap();
        let guard = NativeSourceId::from_index(1).unwrap();
        NativeDiagnosticRecord::Definition(NativeDefinitionDiagnostic {
            definition,
            producer: diagnostic_producer(raw, matches!(product, NativeDiagnosticProduct::LiveJit)),
            comparison_artifact: Some(artifact_key),
            backend: NativeDiagnosticBackend::Cranelift,
            recipe: NativeEmissionRecipe::Ordinary { entry_label: 7 },
            symbol: "dream_probe_run_1".to_owned(),
            catalog_entry,
            sources: vec![
                NativeSourceSite::new(beam, NativeSourceLocation::BeamInstruction { offset: 41 }),
                NativeSourceSite::new(
                    guard,
                    NativeSourceLocation::Synthetic {
                        kind: SyntheticSourceKind::Guard,
                        nearest_beam_offset: Some(41),
                    },
                ),
            ],
            decisions: vec![
                NativeSemanticDecision::TypeFactAvailable {
                    fact_id: NativeTypeFactId::from_index(0).unwrap(),
                    source: beam,
                    value: NativeDiagnosticValue::X(0),
                    fact: NativeTypeFact::SmallInteger,
                },
                NativeSemanticDecision::TypeFactConsumed {
                    fact_id: NativeTypeFactId::from_index(0).unwrap(),
                    source: guard,
                },
                NativeSemanticDecision::Guard {
                    source: guard,
                    kind: NativeGuardKind::SmallInteger,
                    disposition: NativeGuardDisposition::Elided,
                },
                NativeSemanticDecision::HelperCall {
                    source: beam,
                    helper: NativeHelper::StoreInt,
                },
                NativeSemanticDecision::Exit {
                    source: beam,
                    kind: NativeExitKind::Return,
                },
            ],
            evidence: Box::new(NativeCompilerEvidence {
                raw_clif: NativeDiagnosticText::new("function u0:0() system_v { return }"),
                canonical_clif: NativeDiagnosticText::new(
                    "function definition() system_v { return }",
                ),
                vcode: Some(NativeDiagnosticText::new("block0:\n  ret")),
                machine_code: NativeDiagnosticBytes::new(vec![
                    0x55, 0x48, 0x89, 0xe5, 0xe8, 0, 0, 0, 0, 0x5d, 0xc3,
                ]),
                placement,
                source_ranges: vec![
                    NativeMachineSourceRange {
                        start: 0,
                        end: 4,
                        source: guard,
                    },
                    NativeMachineSourceRange {
                        start: 4,
                        end: 11,
                        source: beam,
                    },
                ],
                frame_to_fp_offset: 16,
                alignment: 16,
                relocations: vec![NativeDiagnosticRelocation {
                    offset: 4,
                    width: 4,
                    kind: NativeDiagnosticRelocationKind::Call,
                    backend_kind: "X86CallPCRel4".to_owned(),
                    target: NativeDiagnosticRelocationTarget::Helper(NativeHelper::StoreInt),
                    addend: -4,
                }],
            }),
        })
    }

    fn rejection_record() -> NativeDiagnosticRecord {
        let raw_beam = RawBeamSha256::new([0x33; 32]);
        NativeDiagnosticRecord::Rejection(NativeRejectionDiagnostic {
            raw_beam,
            producer: diagnostic_producer(raw_beam, true),
            comparison_artifact: Some(diagnostic_artifact_key(raw_beam)),
            backend: NativeDiagnosticBackend::Cranelift,
            product: NativeDiagnosticProduct::LiveJit,
            entry_label: 9,
            navigation: vec![NativeDiagnosticMfa::new("probe", "receive", 0, 9)],
            phase: NativeRejectionPhase::Admission,
            reason: NativeRejectionReason::UnsupportedOpcode,
            detail: "unsupported opcode: wait".to_owned(),
            source: Some(NativeSourceLocation::BeamInstruction { offset: 88 }),
        })
    }

    #[test]
    fn definition_records_round_trip_deterministically_for_jit_and_aot() {
        for record in [
            definition_record(NativeDiagnosticProduct::LiveJit),
            definition_record(NativeDiagnosticProduct::StaticArtifact(
                ArtifactKeyDigest::new([0x44; 32]),
            )),
        ] {
            let first = record.canonical_bytes().unwrap();
            let second = record.canonical_bytes().unwrap();
            assert_eq!(first, second);
            let decoded = NativeDiagnosticRecord::decode(&first).unwrap();
            let NativeDiagnosticRecord::Definition(definition) = &decoded else {
                unreachable!()
            };
            assert_eq!(
                definition.producer.dimensions().compiler.shared_flags["opt_level"],
                match definition.definition.product() {
                    NativeDiagnosticProduct::LiveJit => "none",
                    NativeDiagnosticProduct::StaticArtifact(_) => "speed",
                }
            );
            let comparison = definition.comparison_artifact.as_ref().unwrap();
            assert_eq!(comparison.raw_beam(), definition.producer.raw_beam());
            assert_eq!(
                definition.producer.fingerprint(),
                Fingerprint::new(Sha256::digest(definition.producer.canonical_contract()).into())
            );
            assert_ne!(
                definition.producer.canonical_contract(),
                comparison.canonical_bytes()
            );
            assert_eq!(
                definition.evidence.relocations[0].backend_kind,
                "X86CallPCRel4"
            );
            assert_eq!(decoded, record);
        }
    }

    #[test]
    fn rejection_record_round_trips() {
        let record = rejection_record();
        let bytes = record.canonical_bytes().unwrap();

        assert_eq!(NativeDiagnosticRecord::decode(&bytes), Ok(record));
    }

    #[test]
    fn codec_rejects_header_damage_unknown_records_and_trailing_bytes() {
        let bytes = rejection_record().canonical_bytes().unwrap();

        let mut bad_magic = bytes.clone();
        bad_magic[0] ^= 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bad_magic),
            Err(NativeDiagnosticError::InvalidMagic)
        );

        let mut bad_version = bytes.clone();
        bad_version[8..12].copy_from_slice(&2_u32.to_le_bytes());
        assert_eq!(
            NativeDiagnosticRecord::decode(&bad_version),
            Err(NativeDiagnosticError::UnsupportedEncodingVersion(2))
        );

        let mut nonzero_reserved = bytes.clone();
        nonzero_reserved[16] = 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&nonzero_reserved),
            Err(NativeDiagnosticError::NonzeroReserved)
        );

        let mut unknown_record = bytes.clone();
        unknown_record[20] = 99;
        assert_eq!(
            NativeDiagnosticRecord::decode(&unknown_record),
            Err(NativeDiagnosticError::UnknownTag {
                field: "record",
                tag: 99,
            })
        );

        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            NativeDiagnosticRecord::decode(&trailing),
            Err(NativeDiagnosticError::TrailingBytes)
        );
    }

    #[test]
    fn codec_rejects_corrupted_evidence_and_invalid_utf8() {
        let mut bytes = definition_record(NativeDiagnosticProduct::LiveJit)
            .canonical_bytes()
            .unwrap();
        let machine = [0x55, 0x48, 0x89, 0xe5, 0xe8, 0, 0, 0, 0, 0x5d, 0xc3];
        let machine_at = bytes
            .windows(machine.len())
            .position(|window| window == machine)
            .unwrap();
        bytes[machine_at] ^= 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::DigestMismatch {
                field: "machine code",
            })
        );

        let mut bytes = rejection_record().canonical_bytes().unwrap();
        let module_at = bytes
            .windows(b"probe".len())
            .position(|window| window == b"probe")
            .unwrap();
        bytes[module_at] = 0xff;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::InvalidUtf8)
        );
    }

    #[test]
    fn codec_rejects_damaged_artifact_provenance_and_relocation_spelling() {
        let mut bytes = definition_record(NativeDiagnosticProduct::LiveJit)
            .canonical_bytes()
            .unwrap();
        let key_magic = bytes
            .windows(b"DREAMAOT".len())
            .rposition(|window| window == b"DREAMAOT")
            .unwrap();
        bytes[key_magic] ^= 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::InvalidArtifactKey)
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.evidence.relocations[0].backend_kind.clear();
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "relocation backend kind",
            })
        );
    }

    fn unchecked_definition_bytes(record: &NativeDefinitionDiagnostic) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(NATIVE_DIAGNOSTIC_MAGIC);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_ENCODING_VERSION);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_SCHEMA_VERSION);
        put_u32(&mut bytes, 0);
        put_u8(&mut bytes, 1);
        put_u24_reserved(&mut bytes);
        encode_definition(&mut bytes, record);
        bytes
    }

    fn unchecked_rejection_bytes(record: &NativeRejectionDiagnostic) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(NATIVE_DIAGNOSTIC_MAGIC);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_ENCODING_VERSION);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_SCHEMA_VERSION);
        put_u32(&mut bytes, 0);
        put_u8(&mut bytes, 2);
        put_u24_reserved(&mut bytes);
        encode_rejection(&mut bytes, record);
        bytes
    }

    #[test]
    fn codec_rejects_nondense_sources_and_noncanonical_recipe_members() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.sources[0] = NativeSourceSite::new(
            NativeSourceId::from_index(1).unwrap(),
            NativeSourceLocation::BeamInstruction { offset: 41 },
        );
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "source table IDs",
            })
        );

        record.sources[0] = NativeSourceSite::new(
            NativeSourceId::from_index(0).unwrap(),
            NativeSourceLocation::BeamInstruction { offset: 41 },
        );
        record.definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(RawBeamSha256::new([0x11; 32])),
            NativeFunctionIdentity::new(7, NativeFunctionRole::FusedCall),
            vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
        );
        record.recipe = NativeEmissionRecipe::FusedCall {
            members: vec![7, 6],
            selected_entry: 7,
        };
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "recipe members",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.evidence.source_ranges[1].start = 3;
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "machine source ranges",
            })
        );
    }

    #[test]
    fn codec_rejects_noncanonical_navigation_order() {
        let NativeDiagnosticRecord::Rejection(mut record) = rejection_record() else {
            unreachable!()
        };
        record
            .navigation
            .push(NativeDiagnosticMfa::new("probe", "earlier", 0, 8));
        let bytes = unchecked_rejection_bytes(&record);

        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "MFA navigation order",
            })
        );
    }

    #[test]
    fn codec_rejects_dangling_type_fact_references() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.decisions[1] = NativeSemanticDecision::TypeFactConsumed {
            fact_id: NativeTypeFactId::from_index(1).unwrap(),
            source: NativeSourceId::from_index(1).unwrap(),
        };
        let bytes = unchecked_definition_bytes(&record);

        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "consumed type fact reference",
            })
        );
    }

    #[test]
    fn codec_rejects_synthetic_persistence_and_product_mismatch() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::Synthetic,
            NativeFunctionIdentity::new(7, NativeFunctionRole::Entry),
            vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
        );
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "definition raw BEAM identity",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.producer = diagnostic_producer(RawBeamSha256::new([0x12; 32]), true);
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer raw BEAM source",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.comparison_artifact = Some(diagnostic_artifact_key(RawBeamSha256::new([0x12; 32])));
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "comparison raw BEAM source",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        let mut dimensions = diagnostic_dimensions(true);
        dimensions.compiler.backend = "other-backend".to_owned();
        record.producer =
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap();
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer backend",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) = definition_record(
            NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new([0x55; 32])),
        ) else {
            unreachable!()
        };
        record.definition = NativeDiagnosticDefinition::static_artifact(
            RawBeamSha256::new([0x11; 32]),
            ArtifactKeyDigest::new([0x66; 32]),
            NativeFunctionIdentity::new(7, NativeFunctionRole::Entry),
            vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
        );
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "static comparison digest",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) = definition_record(
            NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new([0x55; 32])),
        ) else {
            unreachable!()
        };
        record.comparison_artifact = None;
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "static comparison artifact",
            })
        );
    }

    #[test]
    fn codec_rejects_unnamed_producer_provenance() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        let mut dimensions = diagnostic_dimensions(true);
        dimensions.compiler.version.clear();
        record.producer =
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap();
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer compiler identity",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        let mut dimensions = diagnostic_dimensions(true);
        dimensions.target.cpu_profile = CpuProfile::HostDetected {
            detector: String::new(),
        };
        record.producer =
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap();
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer host detector",
            })
        );
    }

    #[test]
    fn codec_applies_bounds_before_declared_collection_allocation() {
        let mut bytes = rejection_record().canonical_bytes().unwrap();
        let module_offset = bytes
            .windows(b"probe".len())
            .position(|window| window == b"probe")
            .unwrap();
        let navigation_count_offset = module_offset - 16;
        bytes[navigation_count_offset..navigation_count_offset + 8]
            .copy_from_slice(&u64::MAX.to_le_bytes());
        bytes.truncate(navigation_count_offset + 8);

        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::LimitExceeded {
                field: "navigation",
                maximum: NativeDiagnosticDecodeLimits::default().max_navigation_entries,
            })
        );
    }
}
