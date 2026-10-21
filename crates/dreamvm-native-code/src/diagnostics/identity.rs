//! Backend-neutral identity and source vocabulary for native diagnostics.
//!
//! These values identify diagnostic records. They are not part of the native
//! runtime ABI or the persistent artifact manifest.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::{
    ArtifactDimensions, ArtifactKeyDigest, ArtifactMaterialKind, CpuProfile, Fingerprint,
    NativeFunctionIdentity, NativeFunctionRole, NativeHelper, PersistentArtifactError,
    PersistentArtifactKey,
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

/// Definition identity shared by matched AOT and JIT front halves.
///
/// Raw-BEAM definitions can be compared across tiers. A synthetic source is
/// process-local and remains useful for one live diagnostic capture, but it is
/// not a durable cross-process join key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SharedNativeDefinitionIdentity {
    pub(crate) source: BeamSourceIdentity,
    pub(crate) function: NativeFunctionIdentity,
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
    pub(crate) module: String,
    pub(crate) function: String,
    pub(crate) arity: u32,
    pub(crate) entry_label: u32,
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
    pub(crate) shared: SharedNativeDefinitionIdentity,
    pub(crate) product: NativeDiagnosticProduct,
    pub(crate) navigation: Vec<NativeDiagnosticMfa>,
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
    pub(crate) id: NativeSourceId,
    pub(crate) origin: NativeSourceLocation,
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
    pub(crate) value: String,
    pub(crate) sha256: Fingerprint,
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
    pub(crate) value: Vec<u8>,
    pub(crate) sha256: Fingerprint,
}

/// Canonical persistent key carried by a standalone diagnostic record.
///
/// The bytes preserve exact compiler, toolchain, target, code-generation,
/// runtime, capability, and ABI provenance. Construction reuses the artifact
/// key's strict decoder rather than defining a second interpretation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticArtifactKey {
    pub(crate) canonical_bytes: Vec<u8>,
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

    pub(crate) fn decode(bytes: Vec<u8>) -> Result<Self, NativeDiagnosticError> {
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
    pub(crate) canonical_contract: Vec<u8>,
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

    pub(crate) fn decode(bytes: Vec<u8>) -> Result<Self, NativeDiagnosticError> {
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
pub(crate) struct NativeDiagnosticDecodeLimits {
    /// Maximum complete record size.
    pub(crate) max_record_bytes: usize,
    /// Maximum UTF-8 bytes in any one string or text blob.
    pub(crate) max_string_bytes: usize,
    /// Maximum canonical artifact-key or producer-contract carrier bytes.
    pub(crate) max_artifact_key_bytes: usize,
    /// Maximum MFA navigation entries.
    pub(crate) max_navigation_entries: usize,
    /// Maximum source-table entries.
    pub(crate) max_source_entries: usize,
    /// Maximum semantic decisions.
    pub(crate) max_decisions: usize,
    /// Maximum captured machine-code bytes.
    pub(crate) max_machine_code_bytes: usize,
    /// Maximum attributed machine-code ranges.
    pub(crate) max_source_ranges: usize,
    /// Maximum relocation entries.
    pub(crate) max_relocations: usize,
    /// Maximum member entries in one recipe.
    pub(crate) max_recipe_members: usize,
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
        super::codec::encode_record(self)
    }

    /// Decode one strict native diagnostic record using default bounds.
    ///
    /// # Errors
    ///
    /// Returns [`NativeDiagnosticError`] when `bytes` is not one well-formed
    /// record within the default decode bounds.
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
    pub(crate) fn decode_with_limits(
        bytes: &[u8],
        limits: NativeDiagnosticDecodeLimits,
    ) -> Result<Self, NativeDiagnosticError> {
        super::codec::decode_record(bytes, limits)
    }

    pub(crate) fn validate(&self) -> Result<(), NativeDiagnosticError> {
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

pub(crate) fn noncanonical(field: &'static str) -> NativeDiagnosticError {
    NativeDiagnosticError::Noncanonical { field }
}
