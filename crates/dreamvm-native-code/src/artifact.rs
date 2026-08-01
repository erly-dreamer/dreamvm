//! Persistent artifact identity and canonical encoding.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
use sha2::{Digest, Sha256};

use crate::{AbiVersion, CpuProfile, Endianness, ObjectFormat, TargetSpec};

/// Version of [`PersistentArtifactKey::canonical_bytes`].
pub const ARTIFACT_KEY_ENCODING_VERSION: u16 = 1;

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

        out.0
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

        let mut decoder = Decoder::new(bytes);
        if decoder.take(ARTIFACT_KEY_MAGIC.len())? != ARTIFACT_KEY_MAGIC {
            return Err(ArtifactKeyDecodeError::InvalidMagic);
        }
        let version = decoder.u16()?;
        if version != ARTIFACT_KEY_ENCODING_VERSION {
            return Err(ArtifactKeyDecodeError::UnsupportedVersion(version));
        }
        let beam = RawBeamSha256::new(decoder.array()?);

        let schemas = ArtifactSchemaVersions {
            native_abi: AbiVersion::new(decoder.u16()?, decoder.u16()?),
            manifest: decoder.u32()?,
            lowering: decoder.u32()?,
            helper: decoder.u32()?,
            dispatch: decoder.u32()?,
            admission: decoder.u32()?,
            deopt: decoder.u32()?,
            continuation: decoder.u32()?,
            cost: decoder.u32()?,
        };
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
            beam,
            dimensions: ArtifactDimensions {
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

struct Decoder<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Decoder<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ArtifactKeyDecodeError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(ArtifactKeyDecodeError::Truncated)?;
        if end > self.bytes.len() {
            return Err(ArtifactKeyDecodeError::Truncated);
        }
        let value = &self.bytes[self.position..end];
        self.position = end;
        Ok(value)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ArtifactKeyDecodeError> {
        Ok(self.take(N)?.try_into().expect("length checked above"))
    }

    fn u8(&mut self) -> Result<u8, ArtifactKeyDecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ArtifactKeyDecodeError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, ArtifactKeyDecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, ArtifactKeyDecodeError> {
        Ok(u64::from_le_bytes(self.array()?))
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
        let value = self.u64()?;
        if value > limit as u64 {
            return Err(ArtifactKeyDecodeError::Limit {
                what,
                actual: value,
                limit,
            });
        }
        usize::try_from(value).map_err(|_| ArtifactKeyDecodeError::HostSize(what))
    }

    fn string(&mut self, what: &'static str) -> Result<String, ArtifactKeyDecodeError> {
        let len = self.bounded_len(what, MAX_ARTIFACT_KEY_STRING_BYTES)?;
        let bytes = self.take(len)?;
        let value =
            std::str::from_utf8(bytes).map_err(|_| ArtifactKeyDecodeError::InvalidUtf8(what))?;
        Ok(value.to_owned())
    }

    fn string_map(
        &mut self,
        what: &'static str,
    ) -> Result<BTreeMap<String, String>, ArtifactKeyDecodeError> {
        let count = self.bounded_len(what, MAX_ARTIFACT_KEY_COLLECTION_ENTRIES)?;
        let mut values = BTreeMap::new();
        let mut previous: Option<String> = None;
        for _ in 0..count {
            let key = self.string(what)?;
            if previous.as_ref().is_some_and(|value| value >= &key) {
                return Err(ArtifactKeyDecodeError::NonCanonicalOrder(what));
            }
            let value = self.string(what)?;
            previous = Some(key.clone());
            values.insert(key, value);
        }
        Ok(values)
    }

    fn string_set(
        &mut self,
        what: &'static str,
    ) -> Result<BTreeSet<String>, ArtifactKeyDecodeError> {
        let count = self.bounded_len(what, MAX_ARTIFACT_KEY_COLLECTION_ENTRIES)?;
        let mut values = BTreeSet::new();
        let mut previous: Option<String> = None;
        for _ in 0..count {
            let value = self.string(what)?;
            if previous.as_ref().is_some_and(|previous| previous >= &value) {
                return Err(ArtifactKeyDecodeError::NonCanonicalOrder(what));
            }
            previous = Some(value.clone());
            values.insert(value);
        }
        Ok(values)
    }

    fn fingerprint_map(
        &mut self,
        what: &'static str,
    ) -> Result<BTreeMap<String, Fingerprint>, ArtifactKeyDecodeError> {
        let count = self.bounded_len(what, MAX_ARTIFACT_KEY_COLLECTION_ENTRIES)?;
        let mut values = BTreeMap::new();
        let mut previous: Option<String> = None;
        for _ in 0..count {
            let key = self.string(what)?;
            if previous.as_ref().is_some_and(|value| value >= &key) {
                return Err(ArtifactKeyDecodeError::NonCanonicalOrder(what));
            }
            let value = Fingerprint::new(self.array()?);
            previous = Some(key.clone());
            values.insert(key, value);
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

        let mut wrong_magic = bytes.clone();
        wrong_magic[0] ^= 0xff;
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&wrong_magic),
            Err(ArtifactKeyDecodeError::InvalidMagic)
        );

        assert_eq!(
            Decoder::new(&[2]).boolean(),
            Err(ArtifactKeyDecodeError::InvalidBool(2))
        );

        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            PersistentArtifactKey::decode_canonical(&trailing),
            Err(ArtifactKeyDecodeError::TrailingBytes(1))
        );

        let mut unordered = Encoder::default();
        unordered.u64(2);
        unordered.string("z");
        unordered.string("first");
        unordered.string("a");
        unordered.string("second");
        assert_eq!(
            Decoder::new(&unordered.0).string_map("test map"),
            Err(ArtifactKeyDecodeError::NonCanonicalOrder("test map"))
        );
    }
}
