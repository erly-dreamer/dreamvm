//! Persistent artifact identity and canonical encoding.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
use sha2::{Digest, Sha256};

use crate::{AbiVersion, CpuProfile, Endianness, ObjectFormat, TargetSpec};

/// Version of [`PersistentArtifactKey::canonical_bytes`].
pub const ARTIFACT_KEY_ENCODING_VERSION: u16 = 1;

const ARTIFACT_KEY_MAGIC: &[u8; 8] = b"DREAMAOT";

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
    /// Native frame/context ABI.
    pub native_abi: AbiVersion,
    /// Object-manifest format.
    pub manifest: u32,
    /// BEAM-to-native lowering semantics.
    pub lowering: u32,
    /// Runtime-helper catalog and signatures.
    pub helper: u32,
    /// Cross-module dispatch protocol.
    pub dispatch: u32,
    /// Native admission policy.
    pub admission: u32,
    /// Interpreter deoptimization protocol.
    pub deopt: u32,
    /// Parked native-continuation representation.
    pub continuation: u32,
    /// Reduction-cost lowering semantics.
    pub cost: u32,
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

/// Every value dimension that may alter emitted code or its runtime contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDimensions {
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

/// Durable identity of one native artifact.
///
/// The source digest remains the loader-owned [`RawBeamSha256`]. All other
/// fields are value-owned and canonical; native addresses cannot be expressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistentArtifactKey {
    beam: RawBeamSha256,
    dimensions: ArtifactDimensions,
}

impl PersistentArtifactKey {
    /// Construct a persistent key from loader-owned raw source identity.
    ///
    /// # Errors
    ///
    /// Returns [`PersistentArtifactError::SyntheticSource`] when `source` is a
    /// synthetic module with no canonical raw BEAM byte stream.
    pub fn try_new(
        source: BeamSourceIdentity,
        dimensions: ArtifactDimensions,
    ) -> Result<Self, PersistentArtifactError> {
        match source {
            BeamSourceIdentity::RawBeam(beam) => Ok(Self { beam, dimensions }),
            BeamSourceIdentity::Synthetic => Err(PersistentArtifactError::SyntheticSource),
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

    /// Encode the key in its canonical binary form.
    ///
    /// Integers use little-endian encoding. Strings and ordered collections use
    /// `u64` lengths, and maps and sets iterate in bytewise Rust string order.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Encoder::default();
        out.fixed(ARTIFACT_KEY_MAGIC);
        out.u16(ARTIFACT_KEY_ENCODING_VERSION);
        out.fixed(self.beam.as_bytes());

        let schemas = &self.dimensions.schemas;
        out.u16(schemas.native_abi.major());
        out.u16(schemas.native_abi.minor());
        out.u32(schemas.manifest);
        out.u32(schemas.lowering);
        out.u32(schemas.helper);
        out.u32(schemas.dispatch);
        out.u32(schemas.admission);
        out.u32(schemas.deopt);
        out.u32(schemas.continuation);
        out.u32(schemas.cost);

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

        out.0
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
}

impl fmt::Display for PersistentArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SyntheticSource => {
                f.write_str("synthetic modules cannot have persistent AOT artifacts")
            }
        }
    }
}

impl std::error::Error for PersistentArtifactError {}

#[derive(Default)]
struct Encoder(Vec<u8>);

impl Encoder {
    fn fixed(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn boolean(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn string(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.fixed(value.as_bytes());
    }

    fn string_map(&mut self, values: &BTreeMap<String, String>) {
        self.u64(values.len() as u64);
        for (key, value) in values {
            self.string(key);
            self.string(value);
        }
    }

    fn string_set(&mut self, values: &BTreeSet<String>) {
        self.u64(values.len() as u64);
        for value in values {
            self.string(value);
        }
    }

    fn fingerprint_map(&mut self, values: &BTreeMap<String, Fingerprint>) {
        self.u64(values.len() as u64);
        for (name, fingerprint) in values {
            self.string(name);
            self.fixed(fingerprint.as_bytes());
        }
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
            schemas: ArtifactSchemaVersions {
                native_abi: crate::NATIVE_ABI_VERSION,
                manifest: 1,
                lowering: 2,
                helper: 3,
                dispatch: 4,
                admission: 5,
                deopt: 6,
                continuation: 7,
                cost: 8,
            },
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
                otp_release: "29.0.1".to_owned(),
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
            "d6b51d0f5969d90d15b6f44b3153822ae2cdd8e3f16d7ac9edf860ee5d968796"
        );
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

        let mut target_dimensions = dimensions(false);
        target_dimensions.target.triple = "aarch64-unknown-linux-gnu".to_owned();
        assert_ne!(baseline.digest(), key(target_dimensions).digest());
    }
}
