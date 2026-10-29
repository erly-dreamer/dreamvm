//! Persistent artifact identity and canonical encoding.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
use sha2::{Digest, Sha256};

use crate::wire::{BoundedLenError, LeReader, LeWriter};
use crate::{CpuProfile, Endianness, NativeExecutionProduct, ObjectFormat, TargetSpec};

/// Version of [`PersistentArtifactKey::canonical_bytes`].
pub const ARTIFACT_KEY_ENCODING_VERSION: u16 = 2;

const ARTIFACT_KEY_MAGIC: &[u8; 8] = b"DREAMAOT";
const MAX_ARTIFACT_KEY_BYTES: usize = 16 * 1024 * 1024;
const MAX_ARTIFACT_KEY_STRING_BYTES: usize = 1024 * 1024;
const MAX_ARTIFACT_KEY_COLLECTION_ENTRIES: usize = 1_048_576;

/// SHA-256 fingerprint of a versioned artifact input.
///
/// Raw BEAM source identity deliberately uses loader-owned
/// [`RawBeamSha256`], not this generic inventory fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// Construct a fingerprint from canonical SHA-256 bytes.
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the canonical bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

/// SHA-256 of one canonical persistent artifact key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactKeyDigest([u8; 32]);

impl ArtifactKeyDigest {
    /// Construct a digest from canonical SHA-256 bytes.
    ///
    /// This permits generated build glue to define a static registration from
    /// a digest computed while producing the artifact and manifest.
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the canonical digest bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for ArtifactKeyDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

fn write_hex(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    for byte in bytes {
        write!(f, "{byte:02x}")?;
    }
    Ok(())
}

/// Schema versions whose semantics can alter emitted code or binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactSchemaVersions {
    /// Object-manifest format.
    manifest: u32,
    /// BEAM-to-native lowering semantics.
    lowering: u32,
    /// Runtime-helper catalog and signatures.
    helper: u32,
    /// Cross-module dispatch protocol.
    dispatch: u32,
    /// Native admission policy.
    admission: u32,
    /// Interpreter deoptimization protocol.
    deopt: u32,
    /// Parked native-continuation representation.
    continuation: u32,
    /// Reduction-cost lowering semantics.
    cost: u32,
}

impl ArtifactSchemaVersions {
    /// Construct the complete closed schema-version set.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        manifest: u32,
        lowering: u32,
        helper: u32,
        dispatch: u32,
        admission: u32,
        deopt: u32,
        continuation: u32,
        cost: u32,
    ) -> Self {
        Self {
            manifest,
            lowering,
            helper,
            dispatch,
            admission,
            deopt,
            continuation,
            cost,
        }
    }

    /// Object-manifest format.
    pub const fn manifest(self) -> u32 {
        self.manifest
    }

    /// BEAM-to-native lowering semantics.
    pub const fn lowering(self) -> u32 {
        self.lowering
    }

    /// Runtime-helper catalog and signatures.
    pub const fn helper(self) -> u32 {
        self.helper
    }

    /// Cross-module dispatch protocol.
    pub const fn dispatch(self) -> u32 {
        self.dispatch
    }

    /// Native admission policy.
    pub const fn admission(self) -> u32 {
        self.admission
    }

    /// Interpreter deoptimization protocol.
    pub const fn deopt(self) -> u32 {
        self.deopt
    }

    /// Parked native-continuation representation.
    pub const fn continuation(self) -> u32 {
        self.continuation
    }

    /// Reduction-cost lowering semantics.
    pub const fn cost(self) -> u32 {
        self.cost
    }
}

/// Compiler identity and flags shared by all functions in an artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerIdentity {
    /// Backend implementation name.
    pub backend: String,
    /// Exact backend version.
    pub version: String,
    /// Complete ordered shared compiler flag/value set.
    pub shared_flags: BTreeMap<String, String>,
}

/// Code-generation choices not already expressed by the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenPolicy {
    /// Backend optimization-level name.
    pub optimization_level: String,
    /// Generated calling-convention name.
    pub calling_convention: String,
    /// Relocation-model name.
    pub relocation_model: String,
    /// Code-model name.
    pub code_model: String,
    /// Whether frame pointers are retained.
    pub preserve_frame_pointers: bool,
    /// Whether unwind metadata is emitted.
    pub unwind: bool,
    /// Whether each native function receives its own object section.
    pub per_function_sections: bool,
    /// Whether backend libcalls may be assumed colocated with generated text.
    pub use_colocated_libcalls: bool,
}

impl CodegenPolicy {
    /// Initial static-object policy for the baseline x86_64 Linux ELF target.
    pub fn initial_static_object() -> Self {
        Self {
            optimization_level: "speed".to_owned(),
            calling_convention: "system_v".to_owned(),
            relocation_model: "pic".to_owned(),
            code_model: "small".to_owned(),
            preserve_frame_pointers: true,
            unwind: false,
            per_function_sections: true,
            use_colocated_libcalls: false,
        }
    }
}

/// Runtime contract against which an artifact was compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeIdentity {
    /// Supported OTP release whose semantics are targeted.
    pub otp_release: String,
    /// Assembled DREAM runtime profile.
    pub runtime_profile: String,
    /// Exact ordered SHA-256 identities of selected runtime archives.
    pub runtime_archives: BTreeMap<String, Fingerprint>,
    /// Complete ordered compile-time/runtime feature set.
    pub features: BTreeSet<String>,
    /// Complete ordered runtime capability set assumed by lowering.
    pub capabilities: BTreeSet<String>,
    /// Fingerprint of the helper ordinal/signature inventory.
    pub helper_abi: Fingerprint,
    /// Fingerprint of the callable BIF inventory and ABI.
    pub bif_abi: Fingerprint,
}

impl RuntimeIdentity {
    /// Return the first canonical runtime axis that differs from `selected`.
    ///
    /// Runtime composition uses this narrower comparison before a VM retains
    /// a native-text plan. Artifact admission delegates to the same ordering,
    /// so the two boundaries cannot disagree about which runtime dimension is
    /// inexact.
    pub fn first_mismatch(&self, selected: &Self) -> Option<ArtifactDimensionKind> {
        macro_rules! differs {
            ($left:expr, $right:expr, $kind:expr) => {
                if $left != $right {
                    return Some($kind);
                }
            };
        }

        differs!(
            self.otp_release,
            selected.otp_release,
            ArtifactDimensionKind::RuntimeOtpRelease
        );
        differs!(
            self.runtime_profile,
            selected.runtime_profile,
            ArtifactDimensionKind::RuntimeProfile
        );
        differs!(
            self.runtime_archives,
            selected.runtime_archives,
            ArtifactDimensionKind::RuntimeArchives
        );
        differs!(
            self.features,
            selected.features,
            ArtifactDimensionKind::RuntimeFeatures
        );
        differs!(
            self.capabilities,
            selected.capabilities,
            ArtifactDimensionKind::RuntimeCapabilities
        );
        differs!(
            self.helper_abi,
            selected.helper_abi,
            ArtifactDimensionKind::RuntimeHelperAbi
        );
        differs!(
            self.bif_abi,
            selected.bif_abi,
            ArtifactDimensionKind::RuntimeBifAbi
        );
        None
    }
}

/// Every value dimension that may alter emitted code or its runtime contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDimensions {
    /// Exact closed generated/runtime execution product.
    pub product: NativeExecutionProduct,
    /// Native and lowering schema versions.
    pub schemas: ArtifactSchemaVersions,
    /// Compiler implementation and flags.
    pub compiler: CompilerIdentity,
    /// Target, CPU profile, and complete ISA flag input set.
    pub target: TargetSpec,
    /// Backend-neutral code-generation policy.
    pub codegen: CodegenPolicy,
    /// Runtime semantics and callable inventories.
    pub runtime: RuntimeIdentity,
}

/// One closed artifact-key axis that differs from the selected provider.
///
/// The kind is deliberately fixed-size. Candidate caches may retain it, while
/// the potentially large strings, maps, and sets decoded from an untrusted key
/// are dropped after classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtifactDimensionKind {
    /// Object-manifest schema.
    ManifestSchema,
    /// BEAM-to-native lowering schema.
    LoweringSchema,
    /// Runtime-helper schema.
    HelperSchema,
    /// Cross-module dispatch schema.
    DispatchSchema,
    /// Native admission schema.
    AdmissionSchema,
    /// Deoptimization schema.
    DeoptSchema,
    /// Native-continuation schema.
    ContinuationSchema,
    /// Reduction-cost schema.
    CostSchema,
    /// Compiler implementation name.
    CompilerBackend,
    /// Compiler implementation version.
    CompilerVersion,
    /// Complete shared compiler flag map.
    CompilerSharedFlags,
    /// Normalized target triple.
    TargetTriple,
    /// Object-file format.
    TargetObjectFormat,
    /// Target byte order.
    TargetEndianness,
    /// Target pointer width.
    TargetPointerWidth,
    /// CPU feature-selection profile.
    TargetCpuProfile,
    /// Complete ISA flag map.
    TargetIsaFlags,
    /// Backend optimization level.
    CodegenOptimizationLevel,
    /// Generated calling convention.
    CodegenCallingConvention,
    /// Relocation model.
    CodegenRelocationModel,
    /// Code model.
    CodegenCodeModel,
    /// Frame-pointer policy.
    CodegenFramePointers,
    /// Unwind-metadata policy.
    CodegenUnwind,
    /// Per-function section policy.
    CodegenPerFunctionSections,
    /// Colocated-libcall policy.
    CodegenColocatedLibcalls,
    /// Supported OTP release.
    RuntimeOtpRelease,
    /// Assembled runtime profile.
    RuntimeProfile,
    /// Exact runtime archive inventory.
    RuntimeArchives,
    /// Complete compile-time/runtime feature set.
    RuntimeFeatures,
    /// Complete runtime capability set.
    RuntimeCapabilities,
    /// Native helper ABI fingerprint.
    RuntimeHelperAbi,
    /// Callable BIF ABI fingerprint.
    RuntimeBifAbi,
}

impl ArtifactDimensions {
    /// Return the first canonical axis that differs from `selected`.
    ///
    /// This comparison is the admission guard for publicly constructible key
    /// values. Equality of a few familiar fields cannot stand in for the
    /// complete closed current schema.
    pub fn first_mismatch(&self, selected: &Self) -> Option<ArtifactDimensionKind> {
        macro_rules! differs {
            ($left:expr, $right:expr, $kind:expr) => {
                if $left != $right {
                    return Some($kind);
                }
            };
        }

        differs!(
            self.schemas.manifest(),
            selected.schemas.manifest(),
            ArtifactDimensionKind::ManifestSchema
        );
        differs!(
            self.schemas.lowering(),
            selected.schemas.lowering(),
            ArtifactDimensionKind::LoweringSchema
        );
        differs!(
            self.schemas.helper(),
            selected.schemas.helper(),
            ArtifactDimensionKind::HelperSchema
        );
        differs!(
            self.schemas.dispatch(),
            selected.schemas.dispatch(),
            ArtifactDimensionKind::DispatchSchema
        );
        differs!(
            self.schemas.admission(),
            selected.schemas.admission(),
            ArtifactDimensionKind::AdmissionSchema
        );
        differs!(
            self.schemas.deopt(),
            selected.schemas.deopt(),
            ArtifactDimensionKind::DeoptSchema
        );
        differs!(
            self.schemas.continuation(),
            selected.schemas.continuation(),
            ArtifactDimensionKind::ContinuationSchema
        );
        differs!(
            self.schemas.cost(),
            selected.schemas.cost(),
            ArtifactDimensionKind::CostSchema
        );
        differs!(
            self.compiler.backend,
            selected.compiler.backend,
            ArtifactDimensionKind::CompilerBackend
        );
        differs!(
            self.compiler.version,
            selected.compiler.version,
            ArtifactDimensionKind::CompilerVersion
        );
        differs!(
            self.compiler.shared_flags,
            selected.compiler.shared_flags,
            ArtifactDimensionKind::CompilerSharedFlags
        );
        differs!(
            self.target.triple,
            selected.target.triple,
            ArtifactDimensionKind::TargetTriple
        );
        differs!(
            self.target.object_format,
            selected.target.object_format,
            ArtifactDimensionKind::TargetObjectFormat
        );
        differs!(
            self.target.endianness,
            selected.target.endianness,
            ArtifactDimensionKind::TargetEndianness
        );
        differs!(
            self.target.pointer_width,
            selected.target.pointer_width,
            ArtifactDimensionKind::TargetPointerWidth
        );
        differs!(
            self.target.cpu_profile,
            selected.target.cpu_profile,
            ArtifactDimensionKind::TargetCpuProfile
        );
        differs!(
            self.target.isa_flags,
            selected.target.isa_flags,
            ArtifactDimensionKind::TargetIsaFlags
        );
        differs!(
            self.codegen.optimization_level,
            selected.codegen.optimization_level,
            ArtifactDimensionKind::CodegenOptimizationLevel
        );
        differs!(
            self.codegen.calling_convention,
            selected.codegen.calling_convention,
            ArtifactDimensionKind::CodegenCallingConvention
        );
        differs!(
            self.codegen.relocation_model,
            selected.codegen.relocation_model,
            ArtifactDimensionKind::CodegenRelocationModel
        );
        differs!(
            self.codegen.code_model,
            selected.codegen.code_model,
            ArtifactDimensionKind::CodegenCodeModel
        );
        differs!(
            self.codegen.preserve_frame_pointers,
            selected.codegen.preserve_frame_pointers,
            ArtifactDimensionKind::CodegenFramePointers
        );
        differs!(
            self.codegen.unwind,
            selected.codegen.unwind,
            ArtifactDimensionKind::CodegenUnwind
        );
        differs!(
            self.codegen.per_function_sections,
            selected.codegen.per_function_sections,
            ArtifactDimensionKind::CodegenPerFunctionSections
        );
        differs!(
            self.codegen.use_colocated_libcalls,
            selected.codegen.use_colocated_libcalls,
            ArtifactDimensionKind::CodegenColocatedLibcalls
        );
        self.runtime.first_mismatch(&selected.runtime)
    }
}

/// Durable identity of one native artifact.
///
/// The source digest remains the loader-owned [`RawBeamSha256`]. All other
/// fields are value-owned and canonical; native addresses cannot be expressed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PersistentProductInputs {
    Legacy,
    ScopedTermControl {
        plan: Fingerprint,
        layout: Fingerprint,
    },
    ScopedTransaction {
        plan: Fingerprint,
        layout: Fingerprint,
    },
    CanonicalRun {
        plan: Fingerprint,
        layout: Fingerprint,
    },
    ExecutionWordInteger {
        reconstruction: Fingerprint,
        layout: Fingerprint,
    },
}

/// Exact source and selected product inputs of one persistent artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistentArtifactKey {
    inputs: PersistentProductInputs,
    beam: RawBeamSha256,
    dimensions: ArtifactDimensions,
}

impl PersistentArtifactKey {
    /// Construct a persistent key from loader-owned raw source identity.
    ///
    /// # Errors
    ///
    /// Returns [`PersistentArtifactError::SyntheticSource`] when `source` is a
    /// synthetic module with no canonical raw BEAM byte stream, or
    /// [`PersistentArtifactError::RequiredProductFingerprints`] when the
    /// selected product requires producer-specific commitments.
    pub fn try_new(
        source: BeamSourceIdentity,
        dimensions: ArtifactDimensions,
    ) -> Result<Self, PersistentArtifactError> {
        if dimensions.product != NativeExecutionProduct::LegacyOwningAbi12 {
            return Err(PersistentArtifactError::RequiredProductFingerprints);
        }
        match source {
            BeamSourceIdentity::RawBeam(beam) => Ok(Self {
                beam,
                dimensions,
                inputs: PersistentProductInputs::Legacy,
            }),
            BeamSourceIdentity::Synthetic => Err(PersistentArtifactError::SyntheticSource),
        }
    }

    /// Construct the selected integer key with both actual canonical commitments.
    /// Producers must recompute these from the emitted reconstruction and layout.
    ///
    /// # Errors
    /// Rejects synthetic source or a different execution product.
    pub fn try_new_execution_word_integer(
        source: BeamSourceIdentity,
        dimensions: ArtifactDimensions,
        reconstruction: Fingerprint,
        layout: Fingerprint,
    ) -> Result<Self, PersistentArtifactError> {
        if !dimensions.product.is_execution_word_integer() {
            return Err(PersistentArtifactError::WrongProduct);
        }
        match source {
            BeamSourceIdentity::RawBeam(beam) => Ok(Self {
                beam,
                dimensions,
                inputs: PersistentProductInputs::ExecutionWordInteger {
                    reconstruction,
                    layout,
                },
            }),
            BeamSourceIdentity::Synthetic => Err(PersistentArtifactError::SyntheticSource),
        }
    }
    /// Return the selected integer product's two mandatory commitments.
    ///
    /// # Errors
    /// Rejects the historical product, which has no reconstruction commitment.
    pub fn execution_word_integer_fingerprints(
        &self,
    ) -> Result<(Fingerprint, Fingerprint), PersistentArtifactError> {
        match self.inputs {
            PersistentProductInputs::ExecutionWordInteger {
                reconstruction,
                layout,
            } => Ok((reconstruction, layout)),
            PersistentProductInputs::Legacy
            | PersistentProductInputs::ScopedTermControl { .. }
            | PersistentProductInputs::ScopedTransaction { .. }
            | PersistentProductInputs::CanonicalRun { .. } => {
                Err(PersistentArtifactError::WrongProduct)
            }
        }
    }

    /// Construct a scoped term key with actual plan and provider commitments.
    /// The producer recomputes both from the original plan and emitted layout.
    ///
    /// # Errors
    /// Rejects synthetic source or a different execution product.
    pub fn try_new_scoped_term_control(
        source: BeamSourceIdentity,
        dimensions: ArtifactDimensions,
        plan: Fingerprint,
        layout: Fingerprint,
    ) -> Result<Self, PersistentArtifactError> {
        if dimensions.product != NativeExecutionProduct::ScopedTermControlAbi30 {
            return Err(PersistentArtifactError::WrongProduct);
        }
        match source {
            BeamSourceIdentity::RawBeam(beam) => Ok(Self {
                beam,
                dimensions,
                inputs: PersistentProductInputs::ScopedTermControl { plan, layout },
            }),
            BeamSourceIdentity::Synthetic => Err(PersistentArtifactError::SyntheticSource),
        }
    }

    /// Return the scoped term product's mandatory plan and layout commitments.
    ///
    /// # Errors
    /// Rejects every other execution product.
    pub fn scoped_term_control_fingerprints(
        &self,
    ) -> Result<(Fingerprint, Fingerprint), PersistentArtifactError> {
        match self.inputs {
            PersistentProductInputs::ScopedTermControl { plan, layout } => Ok((plan, layout)),
            _ => Err(PersistentArtifactError::WrongProduct),
        }
    }

    /// Construct a transaction key with its actual plan and provider commitments.
    ///
    /// # Errors
    /// Rejects synthetic source or a different execution product.
    pub fn try_new_scoped_transaction(
        source: BeamSourceIdentity,
        dimensions: ArtifactDimensions,
        plan: Fingerprint,
        layout: Fingerprint,
    ) -> Result<Self, PersistentArtifactError> {
        if dimensions.product != NativeExecutionProduct::ScopedTransactionAbi35 {
            return Err(PersistentArtifactError::WrongProduct);
        }
        match source {
            BeamSourceIdentity::RawBeam(beam) => Ok(Self {
                beam,
                dimensions,
                inputs: PersistentProductInputs::ScopedTransaction { plan, layout },
            }),
            BeamSourceIdentity::Synthetic => Err(PersistentArtifactError::SyntheticSource),
        }
    }

    /// Return the transaction product's mandatory plan and layout commitments.
    ///
    /// # Errors
    /// Rejects every other execution product.
    pub fn scoped_transaction_fingerprints(
        &self,
    ) -> Result<(Fingerprint, Fingerprint), PersistentArtifactError> {
        match self.inputs {
            PersistentProductInputs::ScopedTransaction { plan, layout } => Ok((plan, layout)),
            _ => Err(PersistentArtifactError::WrongProduct),
        }
    }

    /// Construct a canonical-run key from the actual source and provider commitments.
    ///
    /// # Errors
    /// Rejects synthetic source or a different execution product.
    pub fn try_new_canonical_run(
        source: BeamSourceIdentity,
        dimensions: ArtifactDimensions,
        plan: Fingerprint,
        layout: Fingerprint,
    ) -> Result<Self, PersistentArtifactError> {
        if dimensions.product != NativeExecutionProduct::CanonicalRunAbi36 {
            return Err(PersistentArtifactError::WrongProduct);
        }
        match source {
            BeamSourceIdentity::RawBeam(beam) => Ok(Self {
                beam,
                dimensions,
                inputs: PersistentProductInputs::CanonicalRun { plan, layout },
            }),
            BeamSourceIdentity::Synthetic => Err(PersistentArtifactError::SyntheticSource),
        }
    }

    /// Return the canonical run's mandatory plan and physical layout commitments.
    ///
    /// # Errors
    /// Rejects every other product.
    pub fn canonical_run_fingerprints(
        &self,
    ) -> Result<(Fingerprint, Fingerprint), PersistentArtifactError> {
        match self.inputs {
            PersistentProductInputs::CanonicalRun { plan, layout } => Ok((plan, layout)),
            _ => Err(PersistentArtifactError::WrongProduct),
        }
    }

    /// Return the exact raw BEAM identity.
    pub const fn beam(&self) -> RawBeamSha256 {
        self.beam
    }

    /// Return all code-generation and runtime dimensions.
    pub const fn dimensions(&self) -> &ArtifactDimensions {
        &self.dimensions
    }

    /// Consume the key and recover its owned dimensions.
    pub(crate) fn into_dimensions(self) -> ArtifactDimensions {
        self.dimensions
    }

    /// Encode the key in its canonical binary form.
    ///
    /// Integers use little-endian encoding. Strings and ordered collections use
    /// `u64` lengths, and maps and sets iterate in bytewise Rust string order.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = KeyEncoder::default();
        out.fixed(ARTIFACT_KEY_MAGIC);
        out.u16(ARTIFACT_KEY_ENCODING_VERSION);
        out.fixed(self.beam.as_bytes());
        out.u8(self.dimensions.product.artifact_discriminant());
        match self.inputs {
            PersistentProductInputs::ScopedTermControl { plan, layout }
            | PersistentProductInputs::ScopedTransaction { plan, layout } => {
                out.fixed(plan.as_bytes());
                out.fixed(layout.as_bytes());
            }
            PersistentProductInputs::CanonicalRun { plan, layout } => {
                out.fixed(b"DREAM-ABI-3.6\0");
                out.fixed(plan.as_bytes());
                out.fixed(layout.as_bytes());
            }
            PersistentProductInputs::Legacy => {}
            PersistentProductInputs::ExecutionWordInteger {
                reconstruction,
                layout,
            } => {
                out.fixed(reconstruction.as_bytes());
                out.fixed(layout.as_bytes());
            }
        }

        let schemas = &self.dimensions.schemas;
        out.u32(schemas.manifest());
        out.u32(schemas.lowering());
        out.u32(schemas.helper());
        out.u32(schemas.dispatch());
        out.u32(schemas.admission());
        out.u32(schemas.deopt());
        out.u32(schemas.continuation());
        out.u32(schemas.cost());

        let compiler = &self.dimensions.compiler;
        out.string(&compiler.backend);
        out.string(&compiler.version);
        out.string_map(&compiler.shared_flags);

        let target = &self.dimensions.target;
        out.string(&target.triple);
        out.u8(match target.object_format {
            ObjectFormat::Elf => 1,
            ObjectFormat::Coff => 2,
            ObjectFormat::MachO => 3,
        });
        out.u8(match target.endianness {
            Endianness::Little => 1,
            Endianness::Big => 2,
        });
        out.u8(target.pointer_width);
        match &target.cpu_profile {
            CpuProfile::Baseline => out.u8(1),
            CpuProfile::Native { cpu_name } => {
                out.u8(2);
                out.string(cpu_name);
            }
            CpuProfile::HostDetected { detector } => {
                out.u8(3);
                out.string(detector);
            }
        }
        out.string_map(&target.isa_flags);

        let codegen = &self.dimensions.codegen;
        out.string(&codegen.optimization_level);
        out.string(&codegen.calling_convention);
        out.string(&codegen.relocation_model);
        out.string(&codegen.code_model);
        out.boolean(codegen.preserve_frame_pointers);
        out.boolean(codegen.unwind);
        out.boolean(codegen.per_function_sections);
        out.boolean(codegen.use_colocated_libcalls);

        let runtime = &self.dimensions.runtime;
        out.string(&runtime.otp_release);
        out.string(&runtime.runtime_profile);
        out.fingerprint_map(&runtime.runtime_archives);
        out.string_set(&runtime.features);
        out.string_set(&runtime.capabilities);
        out.fixed(runtime.helper_abi.as_bytes());
        out.fixed(runtime.bif_abi.as_bytes());

        out.into_inner()
    }

    /// Decode one exact canonical persistent-key encoding.
    ///
    /// The decoder applies hard size bounds, accepts only the current exact
    /// schema, and rejects unordered or duplicate map/set entries. Successful
    /// decoding therefore round-trips byte-for-byte through
    /// [`Self::canonical_bytes`].
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactKeyDecodeError`] for malformed, noncanonical, or
    /// unsupported input.
    pub fn decode_canonical(bytes: &[u8]) -> Result<Self, ArtifactKeyDecodeError> {
        if bytes.len() > MAX_ARTIFACT_KEY_BYTES {
            return Err(ArtifactKeyDecodeError::Limit {
                what: "artifact key bytes",
                actual: bytes.len() as u64,
                limit: MAX_ARTIFACT_KEY_BYTES,
            });
        }

        let mut decoder = KeyDecoder::new(bytes);
        if decoder.take(ARTIFACT_KEY_MAGIC.len())? != ARTIFACT_KEY_MAGIC {
            return Err(ArtifactKeyDecodeError::InvalidMagic);
        }
        let version = decoder.u16()?;
        if version != ARTIFACT_KEY_ENCODING_VERSION {
            return Err(ArtifactKeyDecodeError::UnsupportedVersion(version));
        }
        let beam = RawBeamSha256::new(decoder.array()?);
        let product_discriminant = decoder.u8()?;
        let product = NativeExecutionProduct::from_artifact_discriminant(product_discriminant)
            .ok_or(ArtifactKeyDecodeError::UnknownTag {
                kind: "native execution product",
                tag: product_discriminant,
            })?;

        let inputs = match product {
            NativeExecutionProduct::ScopedTermControlAbi30 => {
                PersistentProductInputs::ScopedTermControl {
                    plan: Fingerprint::new(decoder.array()?),
                    layout: Fingerprint::new(decoder.array()?),
                }
            }
            NativeExecutionProduct::ScopedTransactionAbi35 => {
                PersistentProductInputs::ScopedTransaction {
                    plan: Fingerprint::new(decoder.array()?),
                    layout: Fingerprint::new(decoder.array()?),
                }
            }
            NativeExecutionProduct::CanonicalRunAbi36 => {
                if decoder.take(b"DREAM-ABI-3.6\0".len())? != b"DREAM-ABI-3.6\0" {
                    return Err(ArtifactKeyDecodeError::InvalidMagic);
                }
                PersistentProductInputs::CanonicalRun {
                    plan: Fingerprint::new(decoder.array()?),
                    layout: Fingerprint::new(decoder.array()?),
                }
            }
            NativeExecutionProduct::LegacyOwningAbi12 => PersistentProductInputs::Legacy,
            NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21 => {
                PersistentProductInputs::ExecutionWordInteger {
                    reconstruction: Fingerprint::new(decoder.array()?),
                    layout: Fingerprint::new(decoder.array()?),
                }
            }
        };

        let schemas = ArtifactSchemaVersions::new(
            decoder.u32()?,
            decoder.u32()?,
            decoder.u32()?,
            decoder.u32()?,
            decoder.u32()?,
            decoder.u32()?,
            decoder.u32()?,
            decoder.u32()?,
        );
        let compiler = CompilerIdentity {
            backend: decoder.string("compiler backend")?,
            version: decoder.string("compiler version")?,
            shared_flags: decoder.string_map("compiler shared flags")?,
        };
        let triple = decoder.string("target triple")?;
        let object_format = match decoder.u8()? {
            1 => ObjectFormat::Elf,
            2 => ObjectFormat::Coff,
            3 => ObjectFormat::MachO,
            tag => {
                return Err(ArtifactKeyDecodeError::UnknownTag {
                    kind: "object format",
                    tag,
                });
            }
        };
        let endianness = match decoder.u8()? {
            1 => Endianness::Little,
            2 => Endianness::Big,
            tag => {
                return Err(ArtifactKeyDecodeError::UnknownTag {
                    kind: "endianness",
                    tag,
                });
            }
        };
        let pointer_width = decoder.u8()?;
        let cpu_profile = match decoder.u8()? {
            1 => CpuProfile::Baseline,
            2 => CpuProfile::Native {
                cpu_name: decoder.string("native CPU name")?,
            },
            3 => CpuProfile::HostDetected {
                detector: decoder.string("host CPU detector")?,
            },
            tag => {
                return Err(ArtifactKeyDecodeError::UnknownTag {
                    kind: "CPU profile",
                    tag,
                });
            }
        };
        let target = TargetSpec {
            triple,
            object_format,
            endianness,
            pointer_width,
            cpu_profile,
            isa_flags: decoder.string_map("ISA flags")?,
        };
        let codegen = CodegenPolicy {
            optimization_level: decoder.string("optimization level")?,
            calling_convention: decoder.string("calling convention")?,
            relocation_model: decoder.string("relocation model")?,
            code_model: decoder.string("code model")?,
            preserve_frame_pointers: decoder.boolean()?,
            unwind: decoder.boolean()?,
            per_function_sections: decoder.boolean()?,
            use_colocated_libcalls: decoder.boolean()?,
        };
        let runtime = RuntimeIdentity {
            otp_release: decoder.string("OTP release")?,
            runtime_profile: decoder.string("runtime profile")?,
            runtime_archives: decoder.fingerprint_map("runtime archives")?,
            features: decoder.string_set("runtime features")?,
            capabilities: decoder.string_set("runtime capabilities")?,
            helper_abi: Fingerprint::new(decoder.array()?),
            bif_abi: Fingerprint::new(decoder.array()?),
        };
        if decoder.remaining() != 0 {
            return Err(ArtifactKeyDecodeError::TrailingBytes(decoder.remaining()));
        }

        let key = Self {
            inputs,
            beam,
            dimensions: ArtifactDimensions {
                product,
                schemas,
                compiler,
                target,
                codegen,
                runtime,
            },
        };
        debug_assert_eq!(key.canonical_bytes(), bytes);
        Ok(key)
    }

    /// Hash the canonical encoding with SHA-256.
    pub fn digest(&self) -> ArtifactKeyDigest {
        ArtifactKeyDigest::new(Sha256::digest(self.canonical_bytes()).into())
    }
}

/// Why a loader source identity cannot name a persistent artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistentArtifactError {
    /// No canonical raw BEAM byte stream exists for the module.
    SyntheticSource,
    /// A selected product requires both producer-specific and layout commitments.
    RequiredProductFingerprints,
    /// A product-specific operation received a different closed product.
    WrongProduct,
}

impl fmt::Display for PersistentArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequiredProductFingerprints => {
                f.write_str("selected product requires producer and layout fingerprints")
            }
            Self::WrongProduct => {
                f.write_str("artifact operation requires the exact selected product")
            }
            Self::SyntheticSource => {
                f.write_str("synthetic modules cannot have persistent AOT artifacts")
            }
        }
    }
}

impl std::error::Error for PersistentArtifactError {}

/// Why canonical persistent-key bytes cannot be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactKeyDecodeError {
    /// The fixed key prefix did not match.
    InvalidMagic,
    /// Only the exact current pre-1.0 encoding is accepted.
    UnsupportedVersion(u16),
    /// Input ended before a field was complete.
    Truncated,
    /// Bytes remained after the one encoded key.
    TrailingBytes(usize),
    /// A length or count exceeded its correctness bound.
    Limit {
        /// The bounded field.
        what: &'static str,
        /// Decoded value.
        actual: u64,
        /// Maximum accepted value.
        limit: usize,
    },
    /// A wire length did not fit the host address space.
    HostSize(&'static str),
    /// A tagged value is not defined by this schema.
    UnknownTag {
        /// Tagged value family.
        kind: &'static str,
        /// Unrecognized tag.
        tag: u8,
    },
    /// A boolean was not encoded as zero or one.
    InvalidBool(u8),
    /// A string was not valid UTF-8.
    InvalidUtf8(&'static str),
    /// A map or set was not in strictly increasing canonical order.
    NonCanonicalOrder(&'static str),
}

impl fmt::Display for ArtifactKeyDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid persistent artifact key magic"),
            Self::UnsupportedVersion(version) => {
                write!(
                    f,
                    "unsupported persistent artifact key encoding version {version}"
                )
            }
            Self::Truncated => f.write_str("truncated persistent artifact key"),
            Self::TrailingBytes(bytes) => {
                write!(f, "{bytes} trailing bytes after persistent artifact key")
            }
            Self::Limit {
                what,
                actual,
                limit,
            } => write!(f, "{what} {actual} exceeds limit {limit}"),
            Self::HostSize(what) => write!(f, "{what} does not fit this host's address space"),
            Self::UnknownTag { kind, tag } => write!(f, "unknown {kind} tag {tag}"),
            Self::InvalidBool(value) => write!(f, "invalid artifact key boolean byte {value}"),
            Self::InvalidUtf8(what) => write!(f, "invalid UTF-8 in {what}"),
            Self::NonCanonicalOrder(what) => {
                write!(f, "{what} is not in strictly increasing canonical order")
            }
        }
    }
}

impl std::error::Error for ArtifactKeyDecodeError {}

impl From<BoundedLenError> for ArtifactKeyDecodeError {
    fn from(err: BoundedLenError) -> Self {
        match err {
            BoundedLenError::Truncated => Self::Truncated,
            BoundedLenError::Limit {
                what,
                actual,
                limit,
            } => Self::Limit {
                what,
                actual,
                limit,
            },
            BoundedLenError::HostSize(what) => Self::HostSize(what),
        }
    }
}

#[derive(Default)]
struct KeyEncoder(LeWriter);

impl KeyEncoder {
    fn fixed(&mut self, bytes: &[u8]) {
        self.0.fixed(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.u8(value);
    }

    fn u16(&mut self, value: u16) {
        self.0.u16(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.u32(value);
    }

    fn boolean(&mut self, value: bool) {
        self.0.boolean(value);
    }

    fn string(&mut self, value: &str) {
        self.0.string(value);
    }

    fn string_map(&mut self, values: &BTreeMap<String, String>) {
        self.0.u64(values.len() as u64);
        for (key, value) in values {
            self.string(key);
            self.string(value);
        }
    }

    fn string_set(&mut self, values: &BTreeSet<String>) {
        self.0.u64(values.len() as u64);
        for value in values {
            self.string(value);
        }
    }

    fn fingerprint_map(&mut self, values: &BTreeMap<String, Fingerprint>) {
        self.0.u64(values.len() as u64);
        for (name, fingerprint) in values {
            self.string(name);
            self.fixed(fingerprint.as_bytes());
        }
    }

    #[cfg(test)]
    fn u64(&mut self, value: u64) {
        self.0.u64(value);
    }

    fn into_inner(self) -> Vec<u8> {
        self.0.into_inner()
    }
}

struct KeyDecoder<'a>(LeReader<'a>);

impl<'a> KeyDecoder<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self(LeReader::new(bytes))
    }

    fn remaining(&self) -> usize {
        self.0.remaining()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ArtifactKeyDecodeError> {
        Ok(self.0.take(len)?)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ArtifactKeyDecodeError> {
        Ok(self.0.array()?)
    }

    fn u8(&mut self) -> Result<u8, ArtifactKeyDecodeError> {
        Ok(self.0.u8()?)
    }

    fn u16(&mut self) -> Result<u16, ArtifactKeyDecodeError> {
        Ok(self.0.u16()?)
    }

    fn u32(&mut self) -> Result<u32, ArtifactKeyDecodeError> {
        Ok(self.0.u32()?)
    }

    fn boolean(&mut self) -> Result<bool, ArtifactKeyDecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(ArtifactKeyDecodeError::InvalidBool(value)),
        }
    }

    fn bounded_len(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<usize, ArtifactKeyDecodeError> {
        Ok(self.0.bounded_len(what, limit)?)
    }

    fn string(&mut self, what: &'static str) -> Result<String, ArtifactKeyDecodeError> {
        self.borrowed_string(what).map(str::to_owned)
    }

    fn borrowed_string(&mut self, what: &'static str) -> Result<&'a str, ArtifactKeyDecodeError> {
        let len = self.bounded_len(what, MAX_ARTIFACT_KEY_STRING_BYTES)?;
        let bytes = self.take(len)?;
        let value =
            std::str::from_utf8(bytes).map_err(|_| ArtifactKeyDecodeError::InvalidUtf8(what))?;
        Ok(value)
    }

    fn string_map(
        &mut self,
        what: &'static str,
    ) -> Result<BTreeMap<String, String>, ArtifactKeyDecodeError> {
        let count = self.bounded_len(what, MAX_ARTIFACT_KEY_COLLECTION_ENTRIES)?;
        let mut values = BTreeMap::new();
        let mut previous: Option<&'a str> = None;
        for _ in 0..count {
            let key = self.borrowed_string(what)?;
            if previous.is_some_and(|value| value >= key) {
                return Err(ArtifactKeyDecodeError::NonCanonicalOrder(what));
            }
            let value = self.string(what)?;
            previous = Some(key);
            values.insert(key.to_owned(), value);
        }
        Ok(values)
    }

    fn string_set(
        &mut self,
        what: &'static str,
    ) -> Result<BTreeSet<String>, ArtifactKeyDecodeError> {
        let count = self.bounded_len(what, MAX_ARTIFACT_KEY_COLLECTION_ENTRIES)?;
        let mut values = BTreeSet::new();
        let mut previous: Option<&'a str> = None;
        for _ in 0..count {
            let value = self.borrowed_string(what)?;
            if previous.is_some_and(|previous| previous >= value) {
                return Err(ArtifactKeyDecodeError::NonCanonicalOrder(what));
            }
            previous = Some(value);
            values.insert(value.to_owned());
        }
        Ok(values)
    }

    fn fingerprint_map(
        &mut self,
        what: &'static str,
    ) -> Result<BTreeMap<String, Fingerprint>, ArtifactKeyDecodeError> {
        let count = self.bounded_len(what, MAX_ARTIFACT_KEY_COLLECTION_ENTRIES)?;
        let mut values = BTreeMap::new();
        let mut previous: Option<&'a str> = None;
        for _ in 0..count {
            let key = self.borrowed_string(what)?;
            if previous.is_some_and(|value| value >= key) {
                return Err(ArtifactKeyDecodeError::NonCanonicalOrder(what));
            }
            let value = Fingerprint::new(self.array()?);
            previous = Some(key);
            values.insert(key.to_owned(), value);
        }
        Ok(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_loader::parse_beam;

    fn dimensions(reverse: bool) -> ArtifactDimensions {
        let mut shared_flags = BTreeMap::new();
        let mut isa_flags = BTreeMap::new();
        let mut features = BTreeSet::new();
        let mut capabilities = BTreeSet::new();
        let mut runtime_archives = BTreeMap::new();

        let shared = [("enable_verifier", "true"), ("opt_level", "speed")];
        let isa = [("has_sse3", "false"), ("has_sse2", "true")];
        let feature_values = ["native-code", "runtime-tokio"];
        let capability_values = ["distribution", "timers"];
        let order: Box<dyn Iterator<Item = usize>> = if reverse {
            Box::new((0..2).rev())
        } else {
            Box::new(0..2)
        };
        for index in order {
            shared_flags.insert(shared[index].0.to_owned(), shared[index].1.to_owned());
            isa_flags.insert(isa[index].0.to_owned(), isa[index].1.to_owned());
            features.insert(feature_values[index].to_owned());
            capabilities.insert(capability_values[index].to_owned());
            runtime_archives.insert(
                ["otp", "elixir"][index].to_owned(),
                Fingerprint::new([[0x33; 32], [0x44; 32]][index]),
            );
        }

        ArtifactDimensions {
            product: NativeExecutionProduct::LegacyOwningAbi12,
            schemas: ArtifactSchemaVersions::new(1, 2, 3, 4, 5, 6, 7, 8),
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: "0.127.0".to_owned(),
                shared_flags,
            },
            target: TargetSpec {
                isa_flags,
                ..TargetSpec::baseline_x86_64_linux()
            },
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29.0.5".to_owned(),
                runtime_profile: "full".to_owned(),
                runtime_archives,
                features,
                capabilities,
                helper_abi: Fingerprint::new([0x11; 32]),
                bif_abi: Fingerprint::new([0x22; 32]),
            },
        }
    }

    fn fixture_source() -> BeamSourceIdentity {
        parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("committed factorial fixture parses")
            .source_identity
    }

    fn key(dimensions: ArtifactDimensions) -> PersistentArtifactKey {
        PersistentArtifactKey::try_new(fixture_source(), dimensions)
            .expect("raw BEAM source has persistent identity")
    }

    #[test]
    fn scoped_term_key_keeps_product_commitments_distinct() {
        let mut selected = dimensions(false);
        selected.product = NativeExecutionProduct::ScopedTermControlAbi30;
        let plan = Fingerprint::new([0x71; 32]);
        let layout = Fingerprint::new([0x72; 32]);
        assert_eq!(
            PersistentArtifactKey::try_new(fixture_source(), selected.clone()),
            Err(PersistentArtifactError::RequiredProductFingerprints)
        );
        assert_eq!(
            PersistentArtifactKey::try_new_execution_word_integer(
                fixture_source(),
                selected.clone(),
                plan,
                layout
            ),
            Err(PersistentArtifactError::WrongProduct)
        );
        let key = PersistentArtifactKey::try_new_scoped_term_control(
            fixture_source(),
            selected,
            plan,
            layout,
        )
        .unwrap();
        assert_eq!(key.scoped_term_control_fingerprints(), Ok((plan, layout)));
        assert_eq!(
            key.execution_word_integer_fingerprints(),
            Err(PersistentArtifactError::WrongProduct)
        );
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&key.canonical_bytes()),
            Ok(key)
        );
    }

    #[test]
    fn transaction_key_keeps_commitments_separate_from_term_control() {
        let mut selected = dimensions(false);
        selected.product = NativeExecutionProduct::ScopedTransactionAbi35;
        let plan = Fingerprint::new([0x91; 32]);
        let layout = Fingerprint::new([0x92; 32]);
        assert_eq!(
            PersistentArtifactKey::try_new(fixture_source(), selected.clone()),
            Err(PersistentArtifactError::RequiredProductFingerprints)
        );
        let key = PersistentArtifactKey::try_new_scoped_transaction(
            fixture_source(),
            selected,
            plan,
            layout,
        )
        .unwrap();
        assert_eq!(key.scoped_transaction_fingerprints(), Ok((plan, layout)));
        assert_eq!(
            key.scoped_term_control_fingerprints(),
            Err(PersistentArtifactError::WrongProduct)
        );
        let bytes = key.canonical_bytes();
        assert_eq!(bytes[42], 11);
        assert_eq!(PersistentArtifactKey::decode_canonical(&bytes), Ok(key));
        for end in 43..107 {
            assert!(PersistentArtifactKey::decode_canonical(&bytes[..end]).is_err());
        }
        for retired in 4..=9 {
            let mut invalid = bytes.clone();
            invalid[42] = retired;
            assert!(PersistentArtifactKey::decode_canonical(&invalid).is_err());
        }
    }

    #[test]
    fn canonical_run_key_rejects_transaction_retagging() {
        let mut dimensions = dimensions(false);
        dimensions.product = NativeExecutionProduct::CanonicalRunAbi36;
        let plan = Fingerprint::new([0x31; 32]);
        let layout = Fingerprint::new([0x32; 32]);
        let key = PersistentArtifactKey::try_new_canonical_run(
            fixture_source(),
            dimensions.clone(),
            plan,
            layout,
        )
        .unwrap();
        let bytes = key.canonical_bytes();
        assert_eq!(bytes[42], 12);
        assert_eq!(PersistentArtifactKey::decode_canonical(&bytes), Ok(key));
        let mut retagged = bytes;
        retagged[42] = 11;
        assert!(PersistentArtifactKey::decode_canonical(&retagged).is_err());
        dimensions.product = NativeExecutionProduct::ScopedTransactionAbi35;
        let old = PersistentArtifactKey::try_new_scoped_transaction(
            fixture_source(),
            dimensions,
            plan,
            layout,
        )
        .unwrap();
        let mut retagged = old.canonical_bytes();
        retagged[42] = 12;
        assert!(PersistentArtifactKey::decode_canonical(&retagged).is_err());
    }

    #[test]
    fn integer_product_key_requires_both_closed_fingerprint_fields() {
        let mut selected_dimensions = dimensions(false);
        selected_dimensions.product = NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21;
        assert_eq!(
            PersistentArtifactKey::try_new(fixture_source(), selected_dimensions.clone()),
            Err(PersistentArtifactError::RequiredProductFingerprints)
        );
        // Canonical-field unit inputs; this test grants no producer certificate.
        let reconstruction = Fingerprint::new(Sha256::digest(b"reconstruction-field-unit").into());
        let layout = Fingerprint::new(Sha256::digest(b"layout-field-unit").into());
        let selected_key = PersistentArtifactKey::try_new_execution_word_integer(
            fixture_source(),
            selected_dimensions,
            reconstruction,
            layout,
        )
        .expect("both mandatory fields supplied");
        let bytes = selected_key.canonical_bytes();
        assert_eq!(bytes[42], 10);
        assert_eq!(&bytes[43..75], reconstruction.as_bytes());
        assert_eq!(&bytes[75..107], layout.as_bytes());
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&bytes).unwrap(),
            selected_key
        );
        for end in 43..107 {
            assert!(PersistentArtifactKey::decode_canonical(&bytes[..end]).is_err());
        }
        let mut retired_bytes = bytes.clone();
        retired_bytes[42] = 2;
        assert!(
            PersistentArtifactKey::decode_canonical(&retired_bytes).is_err(),
            "retired integer ABI 2.0 cannot decode as the selected product"
        );
        let mut legacy_bytes = key(dimensions(false)).canonical_bytes();
        legacy_bytes[42] = 10;
        assert!(
            PersistentArtifactKey::decode_canonical(&legacy_bytes).is_err(),
            "legacy fields cannot replace mandatory selected commitments"
        );
    }

    #[test]
    fn synthetic_sources_are_rejected() {
        assert_eq!(
            PersistentArtifactKey::try_new(BeamSourceIdentity::Synthetic, dimensions(false)),
            Err(PersistentArtifactError::SyntheticSource)
        );
    }

    #[test]
    fn canonical_encoding_is_order_and_allocation_independent() {
        let forward = key(dimensions(false));
        let reverse = key(dimensions(true));

        assert_eq!(forward.canonical_bytes(), reverse.canonical_bytes());
        assert_eq!(forward.digest(), reverse.digest());
        assert_ne!(
            forward.dimensions().compiler.backend.as_ptr(),
            reverse.dimensions().compiler.backend.as_ptr(),
            "test inputs should use distinct allocations"
        );
        assert_eq!(
            forward.digest().to_string(),
            "bfd25471ee6ee2d644987ed82f84400943d6b0ec304936bf3c025a97e63cec20"
        );
        let bytes = forward.canonical_bytes();
        assert_eq!(&bytes[..8], b"DREAMAOT");
        assert_eq!(u16::from_le_bytes(bytes[8..10].try_into().unwrap()), 2);
        assert_eq!(&bytes[10..42], forward.beam().as_bytes());
        assert_eq!(bytes[42], 1, "the exact product precedes schema inputs");
        assert_eq!(
            u32::from_le_bytes(bytes[43..47].try_into().unwrap()),
            forward.dimensions().schemas.manifest()
        );
        assert_eq!(
            forward.dimensions().product,
            NativeExecutionProduct::LegacyOwningAbi12
        );
        assert_eq!(forward.dimensions().schemas.lowering(), 2);
        assert_eq!(forward.dimensions().schemas.helper(), 3);
        assert_eq!(forward.dimensions().schemas.dispatch(), 4);
        assert_eq!(forward.dimensions().schemas.admission(), 5);
        assert_eq!(forward.dimensions().schemas.deopt(), 6);
        assert_eq!(forward.dimensions().schemas.continuation(), 7);
        assert_eq!(forward.dimensions().schemas.cost(), 8);
    }

    #[test]
    fn target_cpu_and_isa_dimensions_cannot_alias() {
        let baseline = key(dimensions(false));

        let mut different_isa_dimensions = dimensions(false);
        different_isa_dimensions
            .target
            .isa_flags
            .insert("has_sse2".to_owned(), "false".to_owned());
        assert_ne!(baseline.digest(), key(different_isa_dimensions).digest());

        let mut native_dimensions = dimensions(false);
        native_dimensions.target.cpu_profile = CpuProfile::Native {
            cpu_name: "znver4".to_owned(),
        };
        assert_ne!(baseline.digest(), key(native_dimensions).digest());

        let mut host_dimensions = dimensions(false);
        host_dimensions.target.cpu_profile = CpuProfile::HostDetected {
            detector: "cranelift-native".to_owned(),
        };
        host_dimensions
            .target
            .isa_flags
            .insert("has_avx2".to_owned(), "true".to_owned());
        let host = key(host_dimensions);
        assert_ne!(baseline.digest(), host.digest());
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&host.canonical_bytes()),
            Ok(host)
        );

        let mut target_dimensions = dimensions(false);
        target_dimensions.target.triple = "aarch64-unknown-linux-gnu".to_owned();
        assert_ne!(baseline.digest(), key(target_dimensions).digest());
    }

    #[test]
    fn canonical_key_decoder_round_trips_and_rejects_noncanonical_input() {
        let key = key(dimensions(false));
        let bytes = key.canonical_bytes();
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&bytes),
            Ok(key.clone())
        );

        for tag in [4, 5, 6, 7, 8] {
            let mut rejected_product = bytes.clone();
            rejected_product[42] = tag;
            assert_eq!(
                PersistentArtifactKey::decode_canonical(&rejected_product),
                Err(ArtifactKeyDecodeError::UnknownTag {
                    kind: "native execution product",
                    tag,
                })
            );
        }

        let mut wrong_magic = bytes.clone();
        wrong_magic[0] ^= 0xff;
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&wrong_magic),
            Err(ArtifactKeyDecodeError::InvalidMagic)
        );

        assert_eq!(
            KeyDecoder::new(&[2]).boolean(),
            Err(ArtifactKeyDecodeError::InvalidBool(2))
        );

        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&trailing),
            Err(ArtifactKeyDecodeError::TrailingBytes(1))
        );

        let mut unordered = KeyEncoder::default();
        unordered.u64(2);
        unordered.string("z");
        unordered.string("first");
        unordered.string("a");
        unordered.string("second");
        assert_eq!(
            KeyDecoder::new(&unordered.0.0).string_map("test map"),
            Err(ArtifactKeyDecodeError::NonCanonicalOrder("test map"))
        );
    }
}
