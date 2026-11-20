//! Zero-legacy-spine deterministic boot-image envelope backed by
//! [`dreamvm_core_code`] module payloads (`CodeModule` / `.beam` chunks).
//!
//! Operates directly over `dreamvm-core-code` and `dreamvm-core-word` without
//! depending on `dreamvm-ir` or `dreamvm-loader`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use dreamvm_core_code::CodeModule;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_word::AtomTable;
use sha2::{Digest, Sha256};

use crate::{
    ArchiveSha256, EntryPath, LocatorError, ModuleLocator, SourceIdentity, SourceLocator,
    SourceRole, VirtualRoot,
};

/// Magic prefix identifying a `dreamvm-core-code` boot-image envelope.
pub const CORE_BOOT_IMAGE_MAGIC: &[u8; 8] = b"DREAMCBI";

/// Current envelope wire schema version for [`CoreBootImage`].
pub const CORE_BOOT_IMAGE_SCHEMA_VERSION: u32 = 1;
/// Current `dreamvm-core-code` bytecode stream schema version.
pub const CORE_BYTECODE_STREAM_SCHEMA_VERSION: u32 = 1;
/// Current `dreamvm-core-word` tagged word encoding schema version.
pub const CORE_WORD_ENCODING_SCHEMA_VERSION: u32 = 1;
/// Current `dreamvm-core-bif` table schema version.
pub const CORE_BIF_TABLE_SCHEMA_VERSION: u32 = 1;

/// Fixed 56-byte envelope header length (`magic:8 | schema:4 | flags:4 | body_len:8 | body_sha256:32`).
pub const CORE_BOOT_HEADER_BYTES: usize = 8 + 4 + 4 + 8 + 32;

/// Maximum complete core boot-image size (`512 MiB`).
pub const MAX_CORE_BOOT_IMAGE_BYTES: usize = 512 * 1024 * 1024;
/// Maximum canonical body size.
pub const MAX_CORE_BOOT_BODY_BYTES: usize = MAX_CORE_BOOT_IMAGE_BYTES - CORE_BOOT_HEADER_BYTES;
/// Maximum bytes in each metadata/directory section (`64 MiB`).
pub const MAX_CORE_BOOT_METADATA_BYTES: usize = 64 * 1024 * 1024;
/// Maximum combined opaque payload section size (`384 MiB`).
pub const MAX_CORE_BOOT_PAYLOAD_BYTES: usize = 384 * 1024 * 1024;
/// Maximum source archive entries.
pub const MAX_CORE_BOOT_SOURCES: usize = 64;
/// Maximum module directory entries.
pub const MAX_CORE_BOOT_MODULES: usize = 65_536;
/// Maximum UTF-8 string length in metadata/directory fields.
pub const MAX_CORE_BOOT_STRING_BYTES: usize = 64 * 1024;
/// Maximum bytes in a single module payload (`64 MiB`).
pub const MAX_CORE_BOOT_MODULE_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// 16-byte register-return pair (`(rax, rdx)`, `0` `sret` spills) for hot header probes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreBootProbePair {
    /// Declared body byte length on valid magic, or `0` on invalid/truncated header.
    pub lo: u64,
    /// Bit `0`: valid header (`1`), bits `32..64`: envelope schema version.
    pub hi: u64,
}

/// Zero-`sret`, zero-`panic_bounds_check` probe validating the 56-byte fixed header.
#[inline(never)]
pub fn core_boot_header_probe(bytes: &[u8]) -> CoreBootProbePair {
    let Some((hdr, _)) = bytes.split_first_chunk::<CORE_BOOT_HEADER_BYTES>() else {
        return CoreBootProbePair { lo: 0, hi: 0 };
    };
    let Some((magic, rest)) = hdr.split_first_chunk::<8>() else {
        return CoreBootProbePair { lo: 0, hi: 0 };
    };
    if magic != CORE_BOOT_IMAGE_MAGIC {
        return CoreBootProbePair { lo: 0, hi: 0 };
    }
    let Some((schema_bytes, rest)) = rest.split_first_chunk::<4>() else {
        return CoreBootProbePair { lo: 0, hi: 0 };
    };
    let Some((flags_bytes, rest)) = rest.split_first_chunk::<4>() else {
        return CoreBootProbePair { lo: 0, hi: 0 };
    };
    let Some((body_len_bytes, _)) = rest.split_first_chunk::<8>() else {
        return CoreBootProbePair { lo: 0, hi: 0 };
    };
    let schema = u32::from_le_bytes(*schema_bytes);
    let flags = u32::from_le_bytes(*flags_bytes);
    let body_len = u64::from_le_bytes(*body_len_bytes);
    if flags != 0 || schema == 0 {
        return CoreBootProbePair { lo: 0, hi: 0 };
    }
    CoreBootProbePair {
        lo: body_len,
        hi: 1 | (u64::from(schema) << 32),
    }
}

/// Target byte-order tag recorded in a [`CoreBootImage`] applicability header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CoreBootEndianness {
    /// Little-endian host word layout.
    Little = 1,
    /// Big-endian host word layout.
    Big = 2,
}

impl CoreBootEndianness {
    /// Host target endianness at compile time.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_endian = "little") {
            Self::Little
        } else {
            Self::Big
        }
    }

    pub(crate) const fn wire_tag(self) -> u8 {
        self as u8
    }

    pub(crate) const fn from_wire_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::Little),
            2 => Some(Self::Big),
            _ => None,
        }
    }
}

/// Host pointer width in bits (`64` on 64-bit targets, `32` on 32-bit targets).
pub const CORE_HOST_POINTER_WIDTH_BITS: u8 = usize::BITS as u8;

/// Computes the deterministic SHA-256 toolchain and schema identity digest.
#[must_use]
pub fn compute_core_toolchain_sha256(
    otp_release: &str,
    endianness: CoreBootEndianness,
    pointer_width_bits: u8,
    envelope: u32,
    bytecode_stream: u32,
    word_encoding: u32,
    bif_table: u32,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"DREAM_CORE_TOOLCHAIN_V1\0");
    hasher.update([endianness.wire_tag(), pointer_width_bits]);
    hasher.update(envelope.to_le_bytes());
    hasher.update(bytecode_stream.to_le_bytes());
    hasher.update(word_encoding.to_le_bytes());
    hasher.update(bif_table.to_le_bytes());
    hasher.update((otp_release.len() as u64).to_le_bytes());
    hasher.update(otp_release.as_bytes());
    hasher.finalize().into()
}

/// Computes the deterministic SHA-256 fingerprint of a lowered [`CodeModule`].
#[must_use]
pub fn compute_code_module_sha256(module_name: &str, module: &CodeModule) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"DREAM_CORE_CODE_MODULE_V1\0");
    hasher.update((module_name.len() as u64).to_le_bytes());
    hasher.update(module_name.as_bytes());
    hasher.update(module.md5);
    hasher.update([u8::from(module.on_load_entry_pc.is_some())]);
    hasher.update((module.insns.len() as u64).to_le_bytes());
    hasher.update((module.exports.len() as u64).to_le_bytes());
    for insn in &*module.insns {
        hasher.update(insn.0.to_le_bytes());
    }
    hasher.finalize().into()
}

/// Explicit schema dimensions, host layout, and SHA-256 toolchain identity for a core boot image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreBootSchemas {
    /// Target byte order (`Little` or `Big`).
    pub endianness: CoreBootEndianness,
    /// Host pointer width in bits (`64` or `32`).
    pub pointer_width_bits: u8,
    /// Envelope wire schema version.
    pub envelope: u32,
    /// `dreamvm-core-code` bytecode stream schema version.
    pub bytecode_stream: u32,
    /// `dreamvm-core-word` word encoding schema version.
    pub word_encoding: u32,
    /// `dreamvm-core-bif` table schema version.
    pub bif_table: u32,
    /// SHA-256 digest binding the OTP release, host layout, and schema dimensions.
    pub toolchain_sha256: [u8; 32],
}

impl CoreBootSchemas {
    /// Constructs the current schema set for an explicit OTP release string.
    #[must_use]
    pub fn current_for_otp(otp_release: &str) -> Self {
        let endianness = CoreBootEndianness::current();
        let pointer_width_bits = CORE_HOST_POINTER_WIDTH_BITS;
        Self {
            endianness,
            pointer_width_bits,
            envelope: CORE_BOOT_IMAGE_SCHEMA_VERSION,
            bytecode_stream: CORE_BYTECODE_STREAM_SCHEMA_VERSION,
            word_encoding: CORE_WORD_ENCODING_SCHEMA_VERSION,
            bif_table: CORE_BIF_TABLE_SCHEMA_VERSION,
            toolchain_sha256: compute_core_toolchain_sha256(
                otp_release,
                endianness,
                pointer_width_bits,
                CORE_BOOT_IMAGE_SCHEMA_VERSION,
                CORE_BYTECODE_STREAM_SCHEMA_VERSION,
                CORE_WORD_ENCODING_SCHEMA_VERSION,
                CORE_BIF_TABLE_SCHEMA_VERSION,
            ),
        }
    }
}

/// Value-owned applicability header for a [`CoreBootImage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreBootHeader {
    /// Schema dimensions and toolchain SHA-256.
    pub schemas: CoreBootSchemas,
    /// Exact OTP release string (e.g. `"29.0.5"`).
    pub otp_release: String,
}

impl CoreBootHeader {
    /// Builds a current-schema header for `otp_release`.
    #[must_use]
    pub fn current(otp_release: impl Into<String>) -> Self {
        let otp_release = otp_release.into();
        let schemas = CoreBootSchemas::current_for_otp(&otp_release);
        Self {
            schemas,
            otp_release,
        }
    }
}

/// Hard correctness limits enforced before any heap allocation on decode/encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreBootLimits {
    /// Maximum complete envelope bytes.
    pub max_image_bytes: usize,
    /// Maximum body bytes.
    pub max_body_bytes: usize,
    /// Maximum metadata/source/directory section bytes.
    pub max_metadata_bytes: usize,
    /// Maximum combined payload bytes.
    pub max_payload_bytes: usize,
    /// Maximum source entries.
    pub max_sources: usize,
    /// Maximum module entries.
    pub max_modules: usize,
    /// Maximum UTF-8 string bytes.
    pub max_string_bytes: usize,
    /// Maximum bytes in a single module payload.
    pub max_module_payload_bytes: usize,
}

impl Default for CoreBootLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: MAX_CORE_BOOT_IMAGE_BYTES,
            max_body_bytes: MAX_CORE_BOOT_BODY_BYTES,
            max_metadata_bytes: MAX_CORE_BOOT_METADATA_BYTES,
            max_payload_bytes: MAX_CORE_BOOT_PAYLOAD_BYTES,
            max_sources: MAX_CORE_BOOT_SOURCES,
            max_modules: MAX_CORE_BOOT_MODULES,
            max_string_bytes: MAX_CORE_BOOT_STRING_BYTES,
            max_module_payload_bytes: MAX_CORE_BOOT_MODULE_PAYLOAD_BYTES,
        }
    }
}

/// Input module record backed by `dreamvm-core-code` validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreBootModuleInput {
    /// Source archive identity.
    pub source: SourceIdentity,
    /// Canonical relative archive entry path.
    pub entry: EntryPath,
    /// SHA-256 of the raw `.beam` bytes.
    pub raw_beam_sha256: [u8; 32],
    /// Decoded Erlang module name.
    pub module_name: String,
    /// OTP `beam_lib:md5/1` digest.
    pub md5: [u8; 16],
    /// Whether the module has an `-on_load` hook.
    pub has_on_load: bool,
    /// Number of lowered `Insn` words in the `CodeModule`.
    pub insn_count: u32,
    /// Number of exported functions in the `CodeModule`.
    pub export_count: u32,
    /// SHA-256 of the lowered `CodeModule` fingerprint.
    pub code_module_sha256: [u8; 32],
    /// Validated `.beam` container / chunk payload bytes.
    pub payload: Vec<u8>,
}

impl CoreBootModuleInput {
    /// Validates raw `.beam` bytes via [`dreamvm_core_code::beam_loader::load_beam_module`]
    /// and constructs a [`CoreBootModuleInput`] carrying the pre-validated metadata and payload.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError::InvalidBeam`] when `beam_bytes` fails `dreamvm-core-code`
    /// loading or exceeds [`MAX_CORE_BOOT_MODULE_PAYLOAD_BYTES`].
    pub fn from_beam_bytes(
        source: SourceIdentity,
        entry: EntryPath,
        beam_bytes: Vec<u8>,
    ) -> Result<Self, CoreBootError> {
        if beam_bytes.len() > MAX_CORE_BOOT_MODULE_PAYLOAD_BYTES {
            return Err(CoreBootError::Limit {
                what: "module payload bytes",
                actual: beam_bytes.len() as u64,
                limit: MAX_CORE_BOOT_MODULE_PAYLOAD_BYTES,
            });
        }
        let atoms = AtomTable::with_bootstrap();
        let module = load_beam_module(&beam_bytes, &atoms)
            .map_err(|err| CoreBootError::InvalidBeam(format!("{err:?}")))?;
        let module_name = atoms
            .resolve(module.name_atom)
            .ok_or_else(|| CoreBootError::InvalidBeam("missing module atom".to_owned()))?;
        let raw_beam_sha256: [u8; 32] = Sha256::digest(&beam_bytes).into();
        let code_module_sha256 = compute_code_module_sha256(&module_name, &module);
        let insn_count =
            u32::try_from(module.insns.len()).map_err(|_| CoreBootError::HostSize("insn count"))?;
        let export_count = u32::try_from(module.exports.len())
            .map_err(|_| CoreBootError::HostSize("export count"))?;
        Ok(Self {
            source,
            entry,
            raw_beam_sha256,
            module_name,
            md5: module.md5,
            has_on_load: module.on_load_entry_pc.is_some(),
            insn_count,
            export_count,
            code_module_sha256,
            payload: beam_bytes,
        })
    }
}

/// Directory metadata for one pre-validated core module entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreBootModuleMetadata {
    locator: ModuleLocator,
    source: SourceIdentity,
    raw_beam_sha256: [u8; 32],
    module_name: String,
    md5: [u8; 16],
    has_on_load: bool,
    insn_count: u32,
    export_count: u32,
    code_module_sha256: [u8; 32],
    payload_sha256: [u8; 32],
    payload_len: u64,
}

impl CoreBootModuleMetadata {
    /// Stable source and entry locator.
    #[must_use]
    pub const fn locator(&self) -> &ModuleLocator {
        &self.locator
    }

    /// Exact source archive identity.
    #[must_use]
    pub const fn source(&self) -> &SourceIdentity {
        &self.source
    }

    /// Raw `.beam` SHA-256 digest.
    #[must_use]
    pub const fn raw_beam_sha256(&self) -> &[u8; 32] {
        &self.raw_beam_sha256
    }

    /// Erlang module name.
    #[must_use]
    pub fn module_name(&self) -> &str {
        &self.module_name
    }

    /// OTP `beam_lib:md5/1` digest.
    #[must_use]
    pub const fn md5(&self) -> &[u8; 16] {
        &self.md5
    }

    /// Whether the module has an `-on_load` entrypoint.
    #[must_use]
    pub const fn has_on_load(&self) -> bool {
        self.has_on_load
    }

    /// Number of lowered `Insn` words.
    #[must_use]
    pub const fn insn_count(&self) -> u32 {
        self.insn_count
    }

    /// Number of exported functions.
    #[must_use]
    pub const fn export_count(&self) -> u32 {
        self.export_count
    }

    /// SHA-256 fingerprint of the lowered `CodeModule`.
    #[must_use]
    pub const fn code_module_sha256(&self) -> &[u8; 32] {
        &self.code_module_sha256
    }

    /// SHA-256 of the opaque payload bytes.
    #[must_use]
    pub const fn payload_sha256(&self) -> &[u8; 32] {
        &self.payload_sha256
    }

    /// Byte length of the opaque payload.
    #[must_use]
    pub const fn payload_len(&self) -> u64 {
        self.payload_len
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CoreModuleEntry {
    metadata: CoreBootModuleMetadata,
    payload_offset: u64,
}

/// Owned, decoded, checksum-verified core boot image.
#[derive(Debug, Clone)]
pub struct CoreBootImage {
    bytes: Arc<[u8]>,
    header: CoreBootHeader,
    sources: Vec<SourceIdentity>,
    modules: Vec<CoreModuleEntry>,
    payload_start: usize,
}

impl CoreBootImage {
    /// Canonically encodes and round-trip verifies a [`CoreBootImage`] from
    /// `header`, `sources`, and `modules`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError`] if encoding or self-verification fails.
    pub fn build(
        header: CoreBootHeader,
        sources: Vec<SourceIdentity>,
        modules: Vec<CoreBootModuleInput>,
        limits: CoreBootLimits,
    ) -> Result<Self, CoreBootError> {
        let bytes = encode_core_boot_image(&header, sources, modules, limits)?;
        decode_core_boot_image(bytes, limits)
    }

    /// Decodes and validates a [`CoreBootImage`] from canonical bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError`] if header, body SHA-256, structural bounds, or
    /// canonical ordering checks fail.
    pub fn decode(bytes: Vec<u8>, limits: CoreBootLimits) -> Result<Self, CoreBootError> {
        decode_core_boot_image(bytes, limits)
    }

    /// Envelope header.
    #[must_use]
    pub const fn header(&self) -> &CoreBootHeader {
        &self.header
    }

    /// Canonically ordered source identities.
    #[must_use]
    pub fn sources(&self) -> &[SourceIdentity] {
        &self.sources
    }

    /// Looks up a canonical source identity by locator.
    #[must_use]
    pub fn source(&self, locator: &SourceLocator) -> Option<&SourceIdentity> {
        self.sources
            .binary_search_by(|source| source.locator().cmp(locator))
            .ok()
            .and_then(|idx| self.sources.get(idx))
    }

    /// Canonically ordered module metadata entries.
    pub fn modules(&self) -> impl ExactSizeIterator<Item = &CoreBootModuleMetadata> {
        self.modules.iter().map(|entry| &entry.metadata)
    }

    /// Canonical serialized envelope bytes.
    #[must_use]
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Verifies image applicability, exact source archive digest, and raw `.beam`
    /// digest before selecting one pre-lowered module entry.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError`] only when the selected payload fails bounds or
    /// per-payload SHA-256 integrity checks.
    pub fn select_source_module(
        &self,
        requirements: &CoreBootRequirements,
        expected: &CoreSourceModuleExpectation,
    ) -> Result<CoreModuleApplicability<'_>, CoreBootError> {
        if let CoreBootApplicability::Rejected(rejection) =
            verify_core_boot_applicability(self, requirements)
        {
            return Ok(CoreModuleApplicability::Rejected(
                CoreModuleRejection::Image(rejection),
            ));
        }
        let source_locator = expected.source.locator();
        let Some(image_source) = self.source(source_locator) else {
            return Ok(CoreModuleApplicability::Rejected(
                CoreModuleRejection::SourceMissing(source_locator.clone()),
            ));
        };
        if image_source.archive_sha256() != expected.source.archive_sha256() {
            return Ok(CoreModuleApplicability::Rejected(
                CoreModuleRejection::SourceDigestMismatch {
                    locator: source_locator.clone(),
                    image: image_source.archive_sha256(),
                    runtime: expected.source.archive_sha256(),
                },
            ));
        }
        let locator = expected.locator();
        let Some(selected) = self.lookup(&locator)? else {
            return Ok(CoreModuleApplicability::Rejected(
                CoreModuleRejection::ModuleMissing(locator),
            ));
        };
        if selected.metadata().raw_beam_sha256 != expected.raw_beam_sha256 {
            return Ok(CoreModuleApplicability::Rejected(
                CoreModuleRejection::RawBeamMismatch {
                    locator,
                    image: selected.metadata().raw_beam_sha256,
                    runtime: expected.raw_beam_sha256,
                },
            ));
        }
        Ok(CoreModuleApplicability::Selected(selected))
    }

    /// Looks up one module by `locator` and verifies its per-module SHA-256 digest.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError::PayloadBounds`] or
    /// [`CoreBootError::PayloadChecksum`] if bounds or SHA-256 fail.
    pub fn lookup(
        &self,
        locator: &ModuleLocator,
    ) -> Result<Option<CoreSelectedModule<'_>>, CoreBootError> {
        let Ok(index) = self
            .modules
            .binary_search_by(|entry| entry.metadata.locator.cmp(locator))
        else {
            return Ok(None);
        };
        let entry = self
            .modules
            .get(index)
            .ok_or(CoreBootError::PayloadBounds)?;
        let start = self
            .payload_start
            .checked_add(entry.payload_offset as usize)
            .ok_or(CoreBootError::HostSize("payload offset"))?;
        let length = usize::try_from(entry.metadata.payload_len)
            .map_err(|_| CoreBootError::HostSize("payload length"))?;
        let end = start
            .checked_add(length)
            .ok_or(CoreBootError::HostSize("payload end"))?;
        let payload = self
            .bytes
            .get(start..end)
            .ok_or(CoreBootError::PayloadBounds)?;
        let actual: [u8; 32] = Sha256::digest(payload).into();
        if actual != entry.metadata.payload_sha256 {
            return Err(CoreBootError::PayloadChecksum(locator.clone()));
        }
        Ok(Some(CoreSelectedModule {
            metadata: &entry.metadata,
            payload,
        }))
    }
}

/// Selected directory metadata paired with its checksum-verified payload slice.
#[derive(Debug, Clone, Copy)]
pub struct CoreSelectedModule<'a> {
    metadata: &'a CoreBootModuleMetadata,
    payload: &'a [u8],
}

impl<'a> CoreSelectedModule<'a> {
    /// Directory metadata for this module.
    #[must_use]
    pub const fn metadata(self) -> &'a CoreBootModuleMetadata {
        self.metadata
    }

    /// Checksum-verified payload bytes.
    #[must_use]
    pub const fn payload(self) -> &'a [u8] {
        self.payload
    }

    /// Loads and verifies a [`CodeModule`] directly from the verified payload
    /// into `atoms` via [`dreamvm_core_code::beam_loader::load_beam_module`],
    /// checking that its module name, MD5, `on_load`, instruction/export counts,
    /// and `CodeModule` SHA-256 fingerprint match the directory metadata.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError::InvalidBeam`] or
    /// [`CoreBootError::ContradictoryModule`] if the payload fails loading or
    /// contradicts the checksummed directory record.
    pub fn materialize_code_module(self, atoms: &AtomTable) -> Result<CodeModule, CoreBootError> {
        let module = load_beam_module(self.payload, atoms)
            .map_err(|err| CoreBootError::InvalidBeam(format!("{err:?}")))?;
        let actual_name = atoms
            .resolve(module.name_atom)
            .ok_or_else(|| CoreBootError::InvalidBeam("missing module atom".to_owned()))?;
        if actual_name != self.metadata.module_name
            || module.md5 != self.metadata.md5
            || (module.on_load_entry_pc.is_some()) != self.metadata.has_on_load
            || module.insns.len() != self.metadata.insn_count as usize
            || module.exports.len() != self.metadata.export_count as usize
        {
            return Err(CoreBootError::ContradictoryModule(
                self.metadata.module_name.clone(),
            ));
        }
        let actual_code_sha = compute_code_module_sha256(&actual_name, &module);
        if actual_code_sha != self.metadata.code_module_sha256 {
            return Err(CoreBootError::ContradictoryModule(
                self.metadata.module_name.clone(),
            ));
        }
        Ok(module)
    }
}

/// Compatibility dimension checked by [`verify_core_boot_applicability`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreSchemaDimension {
    /// Envelope wire schema.
    Envelope,
    /// `dreamvm-core-code` bytecode stream schema.
    BytecodeStream,
    /// `dreamvm-core-word` encoding schema.
    WordEncoding,
    /// `dreamvm-core-bif` table schema.
    BifTable,
    /// SHA-256 toolchain/schema digest.
    ToolchainSha256,
}

/// Live runtime requirements checked against a decoded [`CoreBootImage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreBootRequirements {
    /// Expected schema dimensions and toolchain SHA-256.
    pub schemas: CoreBootSchemas,
    /// Expected OTP release string.
    pub otp_release: String,
}

impl CoreBootRequirements {
    /// Current live runtime requirements for `otp_release`.
    #[must_use]
    pub fn current(otp_release: impl Into<String>) -> Self {
        let otp_release = otp_release.into();
        let schemas = CoreBootSchemas::current_for_otp(&otp_release);
        Self {
            schemas,
            otp_release,
        }
    }
}

/// Verdict returned by [`verify_core_boot_applicability`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreBootApplicability {
    /// Every schema dimension, toolchain SHA-256, and OTP release matched.
    Applicable,
    /// Structurally valid image is stale or incompatible with the live VM.
    Rejected(CoreApplicabilityRejection),
}

/// Specific reason a structurally valid [`CoreBootImage`] is not applicable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreApplicabilityRejection {
    /// Target byte-order mismatch (`Little` vs `Big`).
    #[error("core boot-image endianness {image:?} does not match live endianness {runtime:?}")]
    EndiannessMismatch {
        /// Endianness recorded in the image.
        image: CoreBootEndianness,
        /// Endianness of the live host.
        runtime: CoreBootEndianness,
    },
    /// Host pointer-width mismatch (`32` vs `64` bits).
    #[error(
        "core boot-image pointer width {image_bits}-bit does not match live {runtime_bits}-bit host"
    )]
    PointerWidthMismatch {
        /// Pointer width in bits recorded in the image.
        image_bits: u8,
        /// Pointer width in bits of the live host.
        runtime_bits: u8,
    },
    /// Numeric schema dimension mismatch.
    #[error("core boot-image {dimension:?} schema {image} does not match live schema {runtime}")]
    SchemaMismatch {
        /// Mismatched dimension.
        dimension: CoreSchemaDimension,
        /// Value in image.
        image: u32,
        /// Value in live VM.
        runtime: u32,
    },
    /// Toolchain SHA-256 identity mismatch.
    #[error("core boot-image toolchain SHA-256 does not match live runtime")]
    ToolchainDigestMismatch,
    /// OTP release string mismatch.
    #[error("core boot-image OTP release {image:?} does not match live release {runtime:?}")]
    OtpReleaseMismatch {
        /// Release in image.
        image: String,
        /// Release in live VM.
        runtime: String,
    },
}

/// Live source-module expectation checked by [`CoreBootImage::select_source_module`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreSourceModuleExpectation {
    /// Expected source archive identity and SHA-256 digest.
    pub source: SourceIdentity,
    /// Relative archive entry path.
    pub entry: EntryPath,
    /// Expected SHA-256 of the raw `.beam` bytes in the runtime source archive.
    pub raw_beam_sha256: [u8; 32],
}

impl CoreSourceModuleExpectation {
    /// Constructs a live source-module expectation.
    #[must_use]
    pub const fn new(source: SourceIdentity, entry: EntryPath, raw_beam_sha256: [u8; 32]) -> Self {
        Self {
            source,
            entry,
            raw_beam_sha256,
        }
    }

    /// Returns the canonical [`ModuleLocator`] for this module.
    #[must_use]
    pub fn locator(&self) -> ModuleLocator {
        ModuleLocator::new(self.source.locator().clone(), self.entry.clone())
    }
}

/// Verdict returned by [`CoreBootImage::select_source_module`].
#[derive(Debug, Clone)]
pub enum CoreModuleApplicability<'a> {
    /// Applicable and checksum-verified module entry.
    Selected(CoreSelectedModule<'a>),
    /// Stale, absent, or mismatched module entry; caller falls back to raw `.beam`.
    Rejected(CoreModuleRejection),
}

/// Specific reason [`CoreBootImage::select_source_module`] declined an entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreModuleRejection {
    /// Whole-image applicability check rejected the envelope.
    #[error(transparent)]
    Image(#[from] CoreApplicabilityRejection),
    /// Requested source archive is absent from the boot image.
    #[error("core boot image has no source entry for {0:?}")]
    SourceMissing(SourceLocator),
    /// Source archive SHA-256 differs from the live runtime archive.
    #[error("core boot-image source digest for {locator:?} does not match runtime archive")]
    SourceDigestMismatch {
        /// Source locator.
        locator: SourceLocator,
        /// Digest recorded in the boot image.
        image: ArchiveSha256,
        /// Digest of the live runtime archive.
        runtime: ArchiveSha256,
    },
    /// Module locator is absent from the boot-image directory.
    #[error("core boot image has no module entry for {0:?}")]
    ModuleMissing(ModuleLocator),
    /// Raw `.beam` SHA-256 differs from the live runtime `.beam` entry.
    #[error("core boot-image raw .beam digest for {locator:?} does not match runtime archive")]
    RawBeamMismatch {
        /// Module locator.
        locator: ModuleLocator,
        /// Digest recorded in the boot image.
        image: [u8; 32],
        /// Digest of the live `.beam` bytes.
        runtime: [u8; 32],
    },
}

/// Structural, bounds, and integrity failures in the core boot-image envelope.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreBootError {
    /// Magic prefix is not `DREAMCBI`.
    #[error("invalid core boot-image magic")]
    InvalidMagic,
    /// Envelope schema version is unsupported.
    #[error("unsupported core boot-image envelope schema {0}")]
    UnsupportedEnvelopeSchema(u32),
    /// Reserved header flags were non-zero.
    #[error("non-zero core boot-image header flags {0:#x}")]
    HeaderFlags(u32),
    /// Input ended before declared header, body, or record completed.
    #[error("truncated core boot image")]
    Truncated,
    /// Trailing bytes remained after the declared body.
    #[error("{0} trailing bytes after core boot image")]
    TrailingBytes(usize),
    /// A count or size exceeded an explicit `MAX_*` limit.
    #[error("{what} {actual} exceeds limit {limit}")]
    Limit {
        /// Bounded field.
        what: &'static str,
        /// Actual value.
        actual: u64,
        /// Limit.
        limit: usize,
    },
    /// A wire length does not fit the host pointer width.
    #[error("{0} does not fit the host address space")]
    HostSize(&'static str),
    /// Unknown wire tag value.
    #[error("unknown {kind} tag {tag}")]
    UnknownTag {
        /// Tagged field.
        kind: &'static str,
        /// Wire tag.
        tag: u32,
    },
    /// Invalid UTF-8 string.
    #[error("invalid UTF-8 in {0}")]
    InvalidUtf8(&'static str),
    /// Non-canonical or unsafe path locator.
    #[error(transparent)]
    Locator(#[from] LocatorError),
    /// Empty OTP release string.
    #[error("empty supported OTP release")]
    EmptyOtpRelease,
    /// Empty module name.
    #[error("empty module name")]
    EmptyModuleName,
    /// Trailing bytes in a body section.
    #[error("trailing bytes in {0}")]
    SectionTrailing(&'static str),
    /// Whole-body SHA-256 verification failed.
    #[error("core boot-image body checksum mismatch")]
    BodyChecksum,
    /// Per-module payload SHA-256 verification failed.
    #[error("payload checksum mismatch for {0:?}")]
    PayloadChecksum(ModuleLocator),
    /// Sources are not in canonical sorted order.
    #[error("source table is not in canonical order")]
    NonCanonicalSourceOrder,
    /// Duplicate source locator.
    #[error("duplicate source identity for {0:?}")]
    DuplicateSource(SourceLocator),
    /// Out-of-range source ordinal.
    #[error("module source ordinal {0} is out of range")]
    SourceOrdinal(u64),
    /// Modules are not in canonical locator order.
    #[error("module directory is not in canonical order")]
    NonCanonicalModuleOrder,
    /// Duplicate module locator.
    #[error("duplicate module locator {0:?}")]
    DuplicateModule(ModuleLocator),
    /// Duplicate Erlang module name within the boot image.
    #[error("duplicate module name {0:?}")]
    DuplicateModuleName(String),
    /// Module source contradicts source table.
    #[error("module source identity contradicts source table for {0:?}")]
    ContradictorySource(SourceLocator),
    /// Module payload or metadata contradicts directory record.
    #[error("contradictory core module metadata for {0}")]
    ContradictoryModule(String),
    /// `.beam` payload failed `dreamvm-core-code` validation.
    #[error("invalid BEAM module payload: {0}")]
    InvalidBeam(String),
    /// Payload offset/length exceeded payload section bounds.
    #[error("module payload range is outside the payload section")]
    PayloadBounds,
    /// Overlapping payload ranges.
    #[error("module payload ranges overlap")]
    PayloadOverlap,
    /// Gap or trailing bytes in payload layout.
    #[error("module payload layout is not canonical")]
    NonCanonicalPayloadLayout,
}

/// Canonically encodes a deterministic core boot-image envelope from `header`,
/// `sources`, and `modules`.
///
/// # Errors
///
/// Returns [`CoreBootError`] if any input exceeds `limits`, contains duplicate
/// or contradictory sources/modules, or has invalid metadata.
pub fn encode_core_boot_image(
    header: &CoreBootHeader,
    mut sources: Vec<SourceIdentity>,
    modules: Vec<CoreBootModuleInput>,
    limits: CoreBootLimits,
) -> Result<Vec<u8>, CoreBootError> {
    validate_header(header, limits)?;
    if sources.len() > limits.max_sources {
        return Err(limit("source count", sources.len(), limits.max_sources));
    }
    shell_sort_by(&mut sources, Ord::cmp);
    let mut seen_sources = HashSet::with_capacity(sources.len());
    for source in &sources {
        if !seen_sources.insert(source.locator()) {
            return Err(CoreBootError::DuplicateSource(source.locator().clone()));
        }
    }
    let source_by_locator: HashMap<&SourceLocator, (usize, &SourceIdentity)> = sources
        .iter()
        .enumerate()
        .map(|(index, source)| (source.locator(), (index, source)))
        .collect();

    if modules.len() > limits.max_modules {
        return Err(limit("module count", modules.len(), limits.max_modules));
    }
    let mut modules_with_ordinals = Vec::with_capacity(modules.len());
    let mut seen_locators = HashSet::with_capacity(modules.len());
    let mut seen_module_names = HashSet::with_capacity(modules.len());
    for module in modules {
        if module.module_name.is_empty() {
            return Err(CoreBootError::EmptyModuleName);
        }
        if module.module_name.len() > limits.max_string_bytes {
            return Err(limit(
                "module name bytes",
                module.module_name.len(),
                limits.max_string_bytes,
            ));
        }
        if !entry_stem_matches_module_name(module.entry.as_str(), &module.module_name) {
            return Err(CoreBootError::ContradictoryModule(module.module_name));
        }
        if module.payload.len() > limits.max_module_payload_bytes {
            return Err(limit(
                "module payload bytes",
                module.payload.len(),
                limits.max_module_payload_bytes,
            ));
        }
        let Some((ordinal, canonical_source)) = source_by_locator.get(module.source.locator())
        else {
            return Err(CoreBootError::ContradictorySource(
                module.source.locator().clone(),
            ));
        };
        if *canonical_source != &module.source {
            return Err(CoreBootError::ContradictorySource(
                module.source.locator().clone(),
            ));
        }
        let locator = ModuleLocator::new(module.source.locator().clone(), module.entry.clone());
        if !seen_locators.insert(locator.clone()) {
            return Err(CoreBootError::DuplicateModule(locator));
        }
        if !seen_module_names.insert(module.module_name.clone()) {
            return Err(CoreBootError::DuplicateModuleName(module.module_name));
        }
        modules_with_ordinals.push((*ordinal as u64, locator, module));
    }
    shell_sort_by(&mut modules_with_ordinals, |left, right| {
        left.1.cmp(&right.1)
    });

    let mut enc = Encoder::default();
    enc.fixed(CORE_BOOT_IMAGE_MAGIC);
    enc.u32(CORE_BOOT_IMAGE_SCHEMA_VERSION);
    enc.u32(0);
    let body_len_offset = enc.len();
    enc.u64(0);
    let body_sha_offset = enc.len();
    enc.fixed(&[0u8; 32]);
    let body_start = enc.len();

    let metadata_len_offset = enc.len();
    enc.u64(0);
    let metadata_start = enc.len();
    enc.u8(header.schemas.endianness.wire_tag());
    enc.u8(header.schemas.pointer_width_bits);
    enc.u32(header.schemas.envelope);
    enc.u32(header.schemas.bytecode_stream);
    enc.u32(header.schemas.word_encoding);
    enc.u32(header.schemas.bif_table);
    enc.fixed(&header.schemas.toolchain_sha256);
    enc.string(&header.otp_release);
    let metadata_len = enc.len() - metadata_start;
    if metadata_len > limits.max_metadata_bytes {
        return Err(limit(
            "metadata section",
            metadata_len,
            limits.max_metadata_bytes,
        ));
    }
    enc.patch_u64(metadata_len_offset, metadata_len as u64);

    let sources_len_offset = enc.len();
    enc.u64(0);
    let sources_start = enc.len();
    enc.u64(sources.len() as u64);
    for source in &sources {
        enc.u32(role_wire_tag(source.locator().role()));
        enc.string(source.locator().virtual_root().as_str());
        enc.fixed(source.archive_sha256().as_bytes());
    }
    let sources_len = enc.len() - sources_start;
    if sources_len > limits.max_metadata_bytes {
        return Err(limit(
            "source section",
            sources_len,
            limits.max_metadata_bytes,
        ));
    }
    enc.patch_u64(sources_len_offset, sources_len as u64);

    let dir_len_offset = enc.len();
    enc.u64(0);
    let dir_start = enc.len();
    enc.u64(modules_with_ordinals.len() as u64);
    let mut total_payload_bytes: u64 = 0;
    for (source_ordinal, _, module) in &modules_with_ordinals {
        let payload_offset = total_payload_bytes;
        let payload_len = module.payload.len() as u64;
        total_payload_bytes = total_payload_bytes
            .checked_add(payload_len)
            .ok_or_else(|| limit("payload section", usize::MAX, limits.max_payload_bytes))?;
        let payload_sha: [u8; 32] = Sha256::digest(&module.payload).into();
        enc.u64(*source_ordinal);
        enc.string(module.entry.as_str());
        enc.fixed(&module.raw_beam_sha256);
        enc.string(&module.module_name);
        enc.fixed(&module.md5);
        enc.u8(u8::from(module.has_on_load));
        enc.u32(module.insn_count);
        enc.u32(module.export_count);
        enc.fixed(&module.code_module_sha256);
        enc.u64(payload_offset);
        enc.u64(payload_len);
        enc.fixed(&payload_sha);
    }
    let dir_len = enc.len() - dir_start;
    if dir_len > limits.max_metadata_bytes {
        return Err(limit(
            "module directory",
            dir_len,
            limits.max_metadata_bytes,
        ));
    }
    enc.patch_u64(dir_len_offset, dir_len as u64);

    let payload_section_len = usize::try_from(total_payload_bytes)
        .map_err(|_| limit("payload section", usize::MAX, limits.max_payload_bytes))?;
    if payload_section_len > limits.max_payload_bytes {
        return Err(limit(
            "payload section",
            payload_section_len,
            limits.max_payload_bytes,
        ));
    }
    enc.u64(total_payload_bytes);
    for (_, _, module) in modules_with_ordinals {
        enc.fixed(&module.payload);
    }

    let body_len = enc.len() - body_start;
    if body_len > limits.max_body_bytes {
        return Err(limit("body bytes", body_len, limits.max_body_bytes));
    }
    enc.patch_u64(body_len_offset, body_len as u64);
    let body_slice = enc
        .as_slice()
        .get(body_start..)
        .ok_or(CoreBootError::Truncated)?;
    let body_sha: [u8; 32] = Sha256::digest(body_slice).into();
    enc.patch_fixed(body_sha_offset, &body_sha);
    if enc.len() > limits.max_image_bytes {
        return Err(limit("image bytes", enc.len(), limits.max_image_bytes));
    }
    Ok(enc.finish())
}

/// Decodes and verifies a canonical [`CoreBootImage`] envelope without decoding
/// individual module payloads.
///
/// # Errors
///
/// Returns [`CoreBootError`] on invalid magic, unsupported schema version,
/// non-zero flags, truncation, trailing bytes, body checksum mismatch, limit
/// violations, or non-canonical directory/payload layout.
pub fn decode_core_boot_image(
    bytes: impl Into<Arc<[u8]>>,
    limits: CoreBootLimits,
) -> Result<CoreBootImage, CoreBootError> {
    let bytes: Arc<[u8]> = bytes.into();
    if bytes.len() > limits.max_image_bytes {
        return Err(CoreBootError::Limit {
            what: "image bytes",
            actual: bytes.len() as u64,
            limit: limits.max_image_bytes,
        });
    }
    if bytes.len() < CORE_BOOT_HEADER_BYTES {
        return Err(CoreBootError::Truncated);
    }
    let mut cursor = Cursor::new(&bytes);
    if cursor.fixed_array::<8>()? != *CORE_BOOT_IMAGE_MAGIC {
        return Err(CoreBootError::InvalidMagic);
    }
    let envelope = cursor.u32()?;
    if envelope != CORE_BOOT_IMAGE_SCHEMA_VERSION {
        return Err(CoreBootError::UnsupportedEnvelopeSchema(envelope));
    }
    let flags = cursor.u32()?;
    if flags != 0 {
        return Err(CoreBootError::HeaderFlags(flags));
    }
    let body_len_wire = cursor.u64()?;
    let body_len = cursor.host_size(body_len_wire, "body length")?;
    if body_len > limits.max_body_bytes {
        return Err(CoreBootError::Limit {
            what: "body bytes",
            actual: body_len as u64,
            limit: limits.max_body_bytes,
        });
    }
    let expected_body_sha = cursor.fixed_array::<32>()?;
    if cursor.remaining() < body_len {
        return Err(CoreBootError::Truncated);
    }
    if cursor.remaining() > body_len {
        return Err(CoreBootError::TrailingBytes(cursor.remaining() - body_len));
    }
    let body = cursor.fixed(body_len)?;
    let actual_body_sha: [u8; 32] = Sha256::digest(body).into();
    if actual_body_sha != expected_body_sha {
        return Err(CoreBootError::BodyChecksum);
    }

    let mut body_cursor = Cursor::new(body);
    let metadata = body_cursor.section("metadata section", limits.max_metadata_bytes)?;
    let sources_section = body_cursor.section("source section", limits.max_metadata_bytes)?;
    let directory = body_cursor.section("module directory", limits.max_metadata_bytes)?;
    let payloads = body_cursor.section("payload section", limits.max_payload_bytes)?;
    body_cursor.end("body")?;

    let header = decode_header(metadata, limits)?;
    let sources = decode_sources(sources_section, limits)?;
    let modules = decode_modules(directory, &sources, payloads.len(), limits)?;
    let payload_start = payloads.as_ptr() as usize - bytes.as_ptr() as usize;

    Ok(CoreBootImage {
        bytes,
        header,
        sources,
        modules,
        payload_start,
    })
}

/// Checks whether a decoded [`CoreBootImage`] satisfies `requirements`
/// (envelope, bytecode stream, word encoding, BIF table, toolchain SHA-256,
/// and OTP release).
#[must_use]
pub fn verify_core_boot_applicability(
    image: &CoreBootImage,
    requirements: &CoreBootRequirements,
) -> CoreBootApplicability {
    let img = image.header().schemas;
    let req = requirements.schemas;
    if img.endianness != req.endianness {
        return CoreBootApplicability::Rejected(CoreApplicabilityRejection::EndiannessMismatch {
            image: img.endianness,
            runtime: req.endianness,
        });
    }
    if img.pointer_width_bits != req.pointer_width_bits {
        return CoreBootApplicability::Rejected(CoreApplicabilityRejection::PointerWidthMismatch {
            image_bits: img.pointer_width_bits,
            runtime_bits: req.pointer_width_bits,
        });
    }
    for (dimension, iv, rv) in [
        (CoreSchemaDimension::Envelope, img.envelope, req.envelope),
        (
            CoreSchemaDimension::BytecodeStream,
            img.bytecode_stream,
            req.bytecode_stream,
        ),
        (
            CoreSchemaDimension::WordEncoding,
            img.word_encoding,
            req.word_encoding,
        ),
        (CoreSchemaDimension::BifTable, img.bif_table, req.bif_table),
    ] {
        if iv != rv {
            return CoreBootApplicability::Rejected(CoreApplicabilityRejection::SchemaMismatch {
                dimension,
                image: iv,
                runtime: rv,
            });
        }
    }
    if img.toolchain_sha256 != req.toolchain_sha256 {
        return CoreBootApplicability::Rejected(
            CoreApplicabilityRejection::ToolchainDigestMismatch,
        );
    }
    if image.header().otp_release != requirements.otp_release {
        return CoreBootApplicability::Rejected(CoreApplicabilityRejection::OtpReleaseMismatch {
            image: image.header().otp_release.clone(),
            runtime: requirements.otp_release.clone(),
        });
    }
    CoreBootApplicability::Applicable
}

fn shell_sort_by<T>(items: &mut [T], mut cmp: impl FnMut(&T, &T) -> core::cmp::Ordering) {
    let len = items.len();
    let mut gap = len / 2;
    while gap > 0 {
        let mut i = gap;
        while i < len {
            let mut j = i;
            while j >= gap {
                if let Some((head, tail)) = items.split_at_mut_checked(j)
                    && let (Some(left), Some(right)) = (head.get_mut(j - gap), tail.first_mut())
                    && cmp(left, right).is_gt()
                {
                    core::mem::swap(left, right);
                    j -= gap;
                } else {
                    break;
                }
            }
            i += 1;
        }
        gap /= 2;
    }
}

fn entry_stem_matches_module_name(entry_path: &str, module_name: &str) -> bool {
    let path = Path::new(entry_path);
    path.extension().is_some_and(|ext| ext == "beam")
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem == module_name)
}

fn validate_header(header: &CoreBootHeader, limits: CoreBootLimits) -> Result<(), CoreBootError> {
    if !matches!(header.schemas.pointer_width_bits, 32 | 64) {
        return Err(CoreBootError::UnknownTag {
            kind: "pointer width bits",
            tag: u32::from(header.schemas.pointer_width_bits),
        });
    }
    if header.otp_release.is_empty() {
        return Err(CoreBootError::EmptyOtpRelease);
    }
    if header.otp_release.len() > limits.max_string_bytes {
        return Err(limit(
            "OTP release bytes",
            header.otp_release.len(),
            limits.max_string_bytes,
        ));
    }
    Ok(())
}

fn decode_header(bytes: &[u8], limits: CoreBootLimits) -> Result<CoreBootHeader, CoreBootError> {
    let mut cursor = Cursor::new(bytes);
    let endianness_tag = cursor.u8()?;
    let endianness =
        CoreBootEndianness::from_wire_tag(endianness_tag).ok_or(CoreBootError::UnknownTag {
            kind: "endianness",
            tag: u32::from(endianness_tag),
        })?;
    let pointer_width_bits = cursor.u8()?;
    let schemas = CoreBootSchemas {
        endianness,
        pointer_width_bits,
        envelope: cursor.u32()?,
        bytecode_stream: cursor.u32()?,
        word_encoding: cursor.u32()?,
        bif_table: cursor.u32()?,
        toolchain_sha256: cursor.fixed_array::<32>()?,
    };
    let otp_release = cursor.string("OTP release", limits.max_string_bytes)?;
    cursor.end("metadata section")?;
    let header = CoreBootHeader {
        schemas,
        otp_release,
    };
    validate_header(&header, limits)?;
    Ok(header)
}

fn decode_sources(
    bytes: &[u8],
    limits: CoreBootLimits,
) -> Result<Vec<SourceIdentity>, CoreBootError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count_with_min("source count", limits.max_sources, 44)?;
    let mut sources = Vec::with_capacity(count);
    let mut locators = HashSet::with_capacity(count);
    for _ in 0..count {
        let tag = cursor.u32()?;
        let role = role_from_wire_tag(tag).ok_or(CoreBootError::UnknownTag {
            kind: "source role",
            tag,
        })?;
        let root = VirtualRoot::new(cursor.text("virtual root", limits.max_string_bytes)?)?;
        let locator = SourceLocator::new(role, root);
        if !locators.insert(locator.clone()) {
            return Err(CoreBootError::DuplicateSource(locator));
        }
        let digest = ArchiveSha256::new(cursor.fixed_array::<32>()?);
        let source = SourceIdentity::new(locator, digest);
        if sources.last().is_some_and(|previous| previous >= &source) {
            return Err(CoreBootError::NonCanonicalSourceOrder);
        }
        sources.push(source);
    }
    cursor.end("source section")?;
    Ok(sources)
}

fn decode_modules(
    bytes: &[u8],
    sources: &[SourceIdentity],
    payload_bytes: usize,
    limits: CoreBootLimits,
) -> Result<Vec<CoreModuleEntry>, CoreBootError> {
    let mut cursor = Cursor::new(bytes);
    // Minimum per-module record: 8 + 8 + 32 + 8 + 16 + 1 + 4 + 4 + 32 + 8 + 8 + 32 = 161 bytes.
    let count = cursor.count_with_min("module count", limits.max_modules, 161)?;
    let mut modules: Vec<CoreModuleEntry> = Vec::with_capacity(count);
    let mut seen_module_names = HashSet::<String>::with_capacity(count);
    let mut expected_payload_offset = 0_u64;
    for _ in 0..count {
        let source_ordinal = cursor.u64()?;
        let source_index = usize::try_from(source_ordinal)
            .map_err(|_| CoreBootError::SourceOrdinal(source_ordinal))?;
        let source = sources
            .get(source_index)
            .ok_or(CoreBootError::SourceOrdinal(source_ordinal))?
            .clone();
        let entry = EntryPath::new(cursor.text("module entry", limits.max_string_bytes)?)?;
        let locator = ModuleLocator::new(source.locator().clone(), entry.clone());
        if let Some(previous) = modules.last() {
            if previous.metadata.locator == locator {
                return Err(CoreBootError::DuplicateModule(locator));
            }
            if previous.metadata.locator > locator {
                return Err(CoreBootError::NonCanonicalModuleOrder);
            }
        }
        let raw_beam_sha256 = cursor.fixed_array::<32>()?;
        let module_name = cursor.string("module name", limits.max_string_bytes)?;
        if module_name.is_empty() {
            return Err(CoreBootError::EmptyModuleName);
        }
        if !entry_stem_matches_module_name(entry.as_str(), &module_name) {
            return Err(CoreBootError::ContradictoryModule(module_name));
        }
        if !seen_module_names.insert(module_name.clone()) {
            return Err(CoreBootError::DuplicateModuleName(module_name));
        }
        let md5 = cursor.fixed_array::<16>()?;
        let has_on_load_byte = cursor.u8()?;
        let has_on_load = match has_on_load_byte {
            0 => false,
            1 => true,
            other => {
                return Err(CoreBootError::UnknownTag {
                    kind: "has_on_load bool",
                    tag: u32::from(other),
                });
            }
        };
        let insn_count = cursor.u32()?;
        let export_count = cursor.u32()?;
        let code_module_sha256 = cursor.fixed_array::<32>()?;
        let payload_offset = cursor.u64()?;
        let payload_len = cursor.u64()?;
        if payload_len > limits.max_module_payload_bytes as u64 {
            return Err(CoreBootError::Limit {
                what: "module payload bytes",
                actual: payload_len,
                limit: limits.max_module_payload_bytes,
            });
        }
        if payload_offset < expected_payload_offset {
            return Err(CoreBootError::PayloadOverlap);
        }
        if payload_offset > expected_payload_offset {
            return Err(CoreBootError::NonCanonicalPayloadLayout);
        }
        let payload_end = payload_offset
            .checked_add(payload_len)
            .ok_or(CoreBootError::PayloadBounds)?;
        if payload_end > payload_bytes as u64 {
            return Err(CoreBootError::PayloadBounds);
        }
        expected_payload_offset = payload_end;
        let payload_sha256 = cursor.fixed_array::<32>()?;
        modules.push(CoreModuleEntry {
            metadata: CoreBootModuleMetadata {
                locator,
                source,
                raw_beam_sha256,
                module_name,
                md5,
                has_on_load,
                insn_count,
                export_count,
                code_module_sha256,
                payload_sha256,
                payload_len,
            },
            payload_offset,
        });
    }
    cursor.end("module directory")?;
    if expected_payload_offset != payload_bytes as u64 {
        return Err(CoreBootError::NonCanonicalPayloadLayout);
    }
    Ok(modules)
}

const fn role_wire_tag(role: SourceRole) -> u32 {
    match role {
        SourceRole::OtpRuntime => 1,
        SourceRole::ElixirRuntime => 2,
    }
}

const fn role_from_wire_tag(tag: u32) -> Option<SourceRole> {
    match tag {
        1 => Some(SourceRole::OtpRuntime),
        2 => Some(SourceRole::ElixirRuntime),
        _ => None,
    }
}

fn limit(what: &'static str, actual: usize, limit: usize) -> CoreBootError {
    CoreBootError::Limit {
        what,
        actual: actual as u64,
        limit,
    }
}

#[derive(Default)]
struct Encoder {
    bytes: Vec<u8>,
}

impl Encoder {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }

    fn fixed(&mut self, slice: &[u8]) {
        self.bytes.extend_from_slice(slice);
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.fixed(value.as_bytes());
    }

    fn patch_u64(&mut self, offset: usize, value: u64) {
        if let Some(dst) = self.bytes.get_mut(offset..offset + 8) {
            dst.copy_from_slice(&value.to_le_bytes());
        }
    }

    fn patch_fixed(&mut self, offset: usize, value: &[u8]) {
        if let Some(dst) = self.bytes.get_mut(offset..offset + value.len()) {
            dst.copy_from_slice(value);
        }
    }
}

struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    const fn remaining(&self) -> usize {
        self.rest.len()
    }

    #[inline]
    fn fixed(&mut self, len: usize) -> Result<&'a [u8], CoreBootError> {
        let Some((head, tail)) = self.rest.split_at_checked(len) else {
            return Err(CoreBootError::Truncated);
        };
        self.rest = tail;
        Ok(head)
    }

    #[inline]
    fn fixed_array<const N: usize>(&mut self) -> Result<[u8; N], CoreBootError> {
        let Some((head, tail)) = self.rest.split_first_chunk::<N>() else {
            return Err(CoreBootError::Truncated);
        };
        self.rest = tail;
        Ok(*head)
    }

    #[inline]
    fn u8(&mut self) -> Result<u8, CoreBootError> {
        let Some((&b, tail)) = self.rest.split_first() else {
            return Err(CoreBootError::Truncated);
        };
        self.rest = tail;
        Ok(b)
    }

    #[inline]
    fn u32(&mut self) -> Result<u32, CoreBootError> {
        Ok(u32::from_le_bytes(self.fixed_array::<4>()?))
    }

    #[inline]
    fn u64(&mut self) -> Result<u64, CoreBootError> {
        Ok(u64::from_le_bytes(self.fixed_array::<8>()?))
    }

    #[inline]
    fn host_size(&self, wire: u64, what: &'static str) -> Result<usize, CoreBootError> {
        usize::try_from(wire).map_err(|_| CoreBootError::HostSize(what))
    }

    fn count_with_min(
        &mut self,
        what: &'static str,
        max: usize,
        min_bytes_per_item: usize,
    ) -> Result<usize, CoreBootError> {
        let wire = self.u64()?;
        if wire > max as u64 {
            return Err(CoreBootError::Limit {
                what,
                actual: wire,
                limit: max,
            });
        }
        let count = self.host_size(wire, what)?;
        let required = count.saturating_mul(min_bytes_per_item);
        if required > self.remaining() {
            return Err(CoreBootError::Truncated);
        }
        Ok(count)
    }

    #[inline]
    fn section(&mut self, what: &'static str, max: usize) -> Result<&'a [u8], CoreBootError> {
        let wire = self.u64()?;
        if wire > max as u64 {
            return Err(CoreBootError::Limit {
                what,
                actual: wire,
                limit: max,
            });
        }
        let len = self.host_size(wire, what)?;
        self.fixed(len)
    }

    fn text(&mut self, what: &'static str, max: usize) -> Result<&'a str, CoreBootError> {
        let wire = self.u64()?;
        if wire > max as u64 {
            return Err(CoreBootError::Limit {
                what,
                actual: wire,
                limit: max,
            });
        }
        let len = self.host_size(wire, what)?;
        let bytes = self.fixed(len)?;
        std::str::from_utf8(bytes).map_err(|_| CoreBootError::InvalidUtf8(what))
    }

    fn string(&mut self, what: &'static str, max: usize) -> Result<String, CoreBootError> {
        Ok(self.text(what, max)?.to_owned())
    }

    const fn end(&self, what: &'static str) -> Result<(), CoreBootError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(CoreBootError::SectionTrailing(what))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test_toolchain::OtpInstallation;

    fn ensure_canonical_otp() {
        if let Ok(otp) = OtpInstallation::discover() {
            otp.require_canonical_beam()
                .expect("discovered OTP installation must be canonical BEAM");
        }
    }

    fn sample_source(role: SourceRole, root: &str, byte: u8) -> SourceIdentity {
        SourceIdentity::new(
            SourceLocator::new(role, VirtualRoot::new(root).unwrap()),
            ArchiveSha256::new([byte; 32]),
        )
    }

    fn sample_image_bytes(reverse: bool) -> Vec<u8> {
        ensure_canonical_otp();
        let otp = sample_source(SourceRole::OtpRuntime, "/otp", 0x11);
        let elixir = sample_source(SourceRole::ElixirRuntime, "/eli", 0x22);
        let mut sources = vec![otp.clone(), elixir.clone()];
        let mut modules = vec![
            CoreBootModuleInput::from_beam_bytes(
                otp.clone(),
                EntryPath::new("lib/stdlib/ebin/factorial.beam").unwrap(),
                dreamvm_test_fixtures::fixture_bytes("factorial").to_vec(),
            )
            .unwrap(),
            CoreBootModuleInput::from_beam_bytes(
                elixir,
                EntryPath::new("lib/app/ebin/arith.beam").unwrap(),
                dreamvm_test_fixtures::fixture_bytes("arith").to_vec(),
            )
            .unwrap(),
        ];
        if reverse {
            sources.reverse();
            modules.reverse();
        }
        let header = CoreBootHeader::current("29.0.5");
        encode_core_boot_image(&header, sources, modules, CoreBootLimits::default()).unwrap()
    }

    #[test]
    fn core_boot_image_roundtrip_is_deterministic_and_materializes_code_module() {
        let forward = sample_image_bytes(false);
        let reverse = sample_image_bytes(true);
        assert_eq!(forward, reverse, "encoding must be canonical");

        let probe = core_boot_header_probe(&forward);
        assert_eq!(probe.hi & 1, 1);
        assert_eq!(probe.hi >> 32, u64::from(CORE_BOOT_IMAGE_SCHEMA_VERSION));

        let decoded = decode_core_boot_image(forward, CoreBootLimits::default()).unwrap();
        assert_eq!(decoded.modules().len(), 2);

        let req = CoreBootRequirements::current("29.0.5");
        assert_eq!(
            verify_core_boot_applicability(&decoded, &req),
            CoreBootApplicability::Applicable
        );

        let otp = sample_source(SourceRole::OtpRuntime, "/otp", 0x11);
        let loc = ModuleLocator::new(
            otp.locator().clone(),
            EntryPath::new("lib/stdlib/ebin/factorial.beam").unwrap(),
        );
        let selected = decoded.lookup(&loc).unwrap().unwrap();
        assert_eq!(selected.metadata().module_name(), "factorial");
        let atoms = AtomTable::with_bootstrap();
        let code_mod = selected.materialize_code_module(&atoms).unwrap();
        assert_eq!(
            atoms.resolve(code_mod.name_atom).as_deref(),
            Some("factorial")
        );
        assert!(!code_mod.insns.is_empty());
    }

    #[test]
    fn core_boot_image_rejects_tampered_bytes_mismatched_schema_and_truncation() {
        let bytes = sample_image_bytes(false);

        // Truncated header & every prefix before body end.
        for prefix in [0, 4, 8, 24, 55, 64, bytes.len() - 1] {
            assert!(
                decode_core_boot_image(bytes[..prefix].to_vec(), CoreBootLimits::default())
                    .is_err(),
                "prefix {prefix} must fail decode"
            );
        }

        // Trailing byte rejection.
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(matches!(
            decode_core_boot_image(trailing, CoreBootLimits::default()),
            Err(CoreBootError::TrailingBytes(1))
        ));

        // Tampered payload byte triggers BodyChecksum.
        let mut tampered = bytes.clone();
        let last_idx = tampered.len() - 1;
        tampered[last_idx] ^= 0x55;
        assert!(matches!(
            decode_core_boot_image(tampered, CoreBootLimits::default()),
            Err(CoreBootError::BodyChecksum)
        ));

        // Bad envelope schema version in header.
        let mut bad_schema = bytes.clone();
        bad_schema[8..12].copy_from_slice(&99_u32.to_le_bytes());
        assert!(matches!(
            decode_core_boot_image(bad_schema, CoreBootLimits::default()),
            Err(CoreBootError::UnsupportedEnvelopeSchema(99))
        ));

        // Mismatched runtime schema / OTP release / toolchain SHA-256.
        let decoded = decode_core_boot_image(bytes, CoreBootLimits::default()).unwrap();
        let mut wrong_stream = CoreBootRequirements::current("29.0.5");
        wrong_stream.schemas.bytecode_stream += 1;
        assert!(matches!(
            verify_core_boot_applicability(&decoded, &wrong_stream),
            CoreBootApplicability::Rejected(CoreApplicabilityRejection::SchemaMismatch {
                dimension: CoreSchemaDimension::BytecodeStream,
                ..
            })
        ));

        let mut wrong_digest = CoreBootRequirements::current("29.0.5");
        wrong_digest.schemas.toolchain_sha256[0] ^= 0xFF;
        assert_eq!(
            verify_core_boot_applicability(&decoded, &wrong_digest),
            CoreBootApplicability::Rejected(CoreApplicabilityRejection::ToolchainDigestMismatch)
        );

        let wrong_otp = CoreBootRequirements::current("30.0.0");
        assert!(matches!(
            verify_core_boot_applicability(&decoded, &wrong_otp),
            CoreBootApplicability::Rejected(CoreApplicabilityRejection::ToolchainDigestMismatch)
        ));

        // Same toolchain_sha256 but mismatched OTP release string still hits OtpReleaseMismatch.
        let mut only_otp_diff = CoreBootRequirements::current("29.0.5");
        only_otp_diff.otp_release = "29.0.6".to_owned();
        assert!(matches!(
            verify_core_boot_applicability(&decoded, &only_otp_diff),
            CoreBootApplicability::Rejected(CoreApplicabilityRejection::OtpReleaseMismatch { .. })
        ));
    }

    #[test]
    fn core_boot_image_enforces_limits_and_detects_code_fingerprint_mismatch() {
        let bytes = sample_image_bytes(false);
        let tight = CoreBootLimits {
            max_modules: 1,
            ..CoreBootLimits::default()
        };
        assert!(matches!(
            decode_core_boot_image(bytes, tight),
            Err(CoreBootError::Limit {
                what: "module count",
                ..
            })
        ));

        let otp = sample_source(SourceRole::OtpRuntime, "/otp", 0x11);
        let mut input = CoreBootModuleInput::from_beam_bytes(
            otp.clone(),
            EntryPath::new("lib/stdlib/ebin/factorial.beam").unwrap(),
            dreamvm_test_fixtures::fixture_bytes("factorial").to_vec(),
        )
        .unwrap();
        input.code_module_sha256[0] ^= 0xFF;
        let bad_bytes = encode_core_boot_image(
            &CoreBootHeader::current("29.0.5"),
            vec![otp.clone()],
            vec![input],
            CoreBootLimits::default(),
        )
        .unwrap();
        let decoded = decode_core_boot_image(bad_bytes, CoreBootLimits::default()).unwrap();
        let loc = ModuleLocator::new(
            otp.locator().clone(),
            EntryPath::new("lib/stdlib/ebin/factorial.beam").unwrap(),
        );
        let selected = decoded.lookup(&loc).unwrap().unwrap();
        let atoms = AtomTable::with_bootstrap();
        assert!(matches!(
            selected.materialize_code_module(&atoms),
            Err(CoreBootError::ContradictoryModule(_))
        ));
    }

    #[test]
    fn core_boot_image_verifies_endianness_pointer_width_select_source_module_and_duplicate_names()
    {
        ensure_canonical_otp();
        let otp = sample_source(SourceRole::OtpRuntime, "/otp", 0x11);
        let raw_factorial = dreamvm_test_fixtures::fixture_bytes("factorial");
        let raw_sha: [u8; 32] = Sha256::digest(raw_factorial).into();
        let entry = EntryPath::new("lib/stdlib/ebin/factorial.beam").unwrap();
        let image = CoreBootImage::build(
            CoreBootHeader::current("29.0.5"),
            vec![otp.clone()],
            vec![
                CoreBootModuleInput::from_beam_bytes(
                    otp.clone(),
                    entry.clone(),
                    raw_factorial.to_vec(),
                )
                .unwrap(),
            ],
            CoreBootLimits::default(),
        )
        .unwrap();

        let req = CoreBootRequirements::current("29.0.5");

        // EndiannessMismatch rejection.
        let mut wrong_endian = req.clone();
        wrong_endian.schemas.endianness = match wrong_endian.schemas.endianness {
            CoreBootEndianness::Little => CoreBootEndianness::Big,
            CoreBootEndianness::Big => CoreBootEndianness::Little,
        };
        assert!(matches!(
            verify_core_boot_applicability(&image, &wrong_endian),
            CoreBootApplicability::Rejected(CoreApplicabilityRejection::EndiannessMismatch { .. })
        ));

        // PointerWidthMismatch rejection.
        let mut wrong_width = req.clone();
        wrong_width.schemas.pointer_width_bits = if wrong_width.schemas.pointer_width_bits == 64 {
            32
        } else {
            64
        };
        assert!(matches!(
            verify_core_boot_applicability(&image, &wrong_width),
            CoreBootApplicability::Rejected(
                CoreApplicabilityRejection::PointerWidthMismatch { .. }
            )
        ));

        // Per-module `select_source_module` happy path and all 4 fallback rejection paths.
        let ok_exp = CoreSourceModuleExpectation::new(otp.clone(), entry.clone(), raw_sha);
        assert!(matches!(
            image.select_source_module(&req, &ok_exp).unwrap(),
            CoreModuleApplicability::Selected(sel) if sel.metadata().module_name() == "factorial"
        ));

        let missing_src = sample_source(SourceRole::ElixirRuntime, "/eli", 0x22);
        let missing_src_exp = CoreSourceModuleExpectation::new(missing_src, entry.clone(), raw_sha);
        assert!(matches!(
            image.select_source_module(&req, &missing_src_exp).unwrap(),
            CoreModuleApplicability::Rejected(CoreModuleRejection::SourceMissing(_))
        ));

        let wrong_src_sha = sample_source(SourceRole::OtpRuntime, "/otp", 0x99);
        let wrong_src_exp = CoreSourceModuleExpectation::new(wrong_src_sha, entry.clone(), raw_sha);
        assert!(matches!(
            image.select_source_module(&req, &wrong_src_exp).unwrap(),
            CoreModuleApplicability::Rejected(CoreModuleRejection::SourceDigestMismatch { .. })
        ));

        let missing_mod_exp = CoreSourceModuleExpectation::new(
            otp.clone(),
            EntryPath::new("lib/stdlib/ebin/lists.beam").unwrap(),
            raw_sha,
        );
        assert!(matches!(
            image.select_source_module(&req, &missing_mod_exp).unwrap(),
            CoreModuleApplicability::Rejected(CoreModuleRejection::ModuleMissing(_))
        ));

        let mut wrong_beam_sha = raw_sha;
        wrong_beam_sha[0] ^= 0xFF;
        let wrong_beam_exp = CoreSourceModuleExpectation::new(otp.clone(), entry, wrong_beam_sha);
        assert!(matches!(
            image.select_source_module(&req, &wrong_beam_exp).unwrap(),
            CoreModuleApplicability::Rejected(CoreModuleRejection::RawBeamMismatch { .. })
        ));

        // Duplicate `module_name` under distinct entry paths (`lib/a/ebin/factorial.beam`
        // and `lib/b/ebin/factorial.beam`) is rejected.
        let dup_a = CoreBootModuleInput::from_beam_bytes(
            otp.clone(),
            EntryPath::new("lib/a/ebin/factorial.beam").unwrap(),
            raw_factorial.to_vec(),
        )
        .unwrap();
        let dup_b = CoreBootModuleInput::from_beam_bytes(
            otp.clone(),
            EntryPath::new("lib/b/ebin/factorial.beam").unwrap(),
            raw_factorial.to_vec(),
        )
        .unwrap();
        assert!(matches!(
            encode_core_boot_image(
                &CoreBootHeader::current("29.0.5"),
                vec![otp.clone()],
                vec![dup_a, dup_b],
                CoreBootLimits::default(),
            ),
            Err(CoreBootError::DuplicateModuleName(ref name)) if name == "factorial"
        ));

        // Filename stem mismatch (`wrong_stem.beam` carrying `factorial`) is rejected.
        let bad_stem = CoreBootModuleInput::from_beam_bytes(
            otp.clone(),
            EntryPath::new("lib/a/ebin/wrong_stem.beam").unwrap(),
            raw_factorial.to_vec(),
        )
        .unwrap();
        assert!(matches!(
            encode_core_boot_image(
                &CoreBootHeader::current("29.0.5"),
                vec![otp],
                vec![bad_stem],
                CoreBootLimits::default(),
            ),
            Err(CoreBootError::ContradictoryModule(ref name)) if name == "factorial"
        ));
    }

    #[test]
    fn canonical_permutations_match_golden_and_lookup_is_bounded() {
        let forward = sample_image_bytes(false);
        let reverse = sample_image_bytes(true);
        assert_eq!(
            forward, reverse,
            "canonical permutations must produce identical bytes"
        );

        let decoded = CoreBootImage::decode(forward.clone(), CoreBootLimits::default()).unwrap();
        assert_eq!(
            decoded.sources()[0].locator().role(),
            SourceRole::OtpRuntime
        );
        assert_eq!(decoded.modules().len(), 2);

        // Corrupt only arith's payload while re-computing the outer body SHA-256:
        // looking up factorial must remain bounded to factorial's payload and succeed,
        // whereas looking up arith must detect PayloadChecksum.
        let otp = sample_source(SourceRole::OtpRuntime, "/otp", 0x11);
        let elixir = sample_source(SourceRole::ElixirRuntime, "/eli", 0x22);
        let fac_loc = ModuleLocator::new(
            otp.locator().clone(),
            EntryPath::new("lib/stdlib/ebin/factorial.beam").unwrap(),
        );
        let arith_loc = ModuleLocator::new(
            elixir.locator().clone(),
            EntryPath::new("lib/app/ebin/arith.beam").unwrap(),
        );
        assert_eq!(
            decoded
                .lookup(&fac_loc)
                .unwrap()
                .unwrap()
                .metadata()
                .module_name(),
            "factorial"
        );

        let mut corrupted_bytes = forward;
        let last_idx = corrupted_bytes.len() - 1;
        corrupted_bytes[last_idx] ^= 0x80;
        let body_digest: [u8; 32] =
            Sha256::digest(&corrupted_bytes[CORE_BOOT_HEADER_BYTES..]).into();
        corrupted_bytes[24..56].copy_from_slice(&body_digest);

        let corrupted = CoreBootImage::decode(corrupted_bytes, CoreBootLimits::default()).unwrap();
        assert_eq!(
            corrupted
                .lookup(&fac_loc)
                .unwrap()
                .unwrap()
                .metadata()
                .module_name(),
            "factorial",
            "lookup of factorial must not fail when sibling arith payload is corrupted"
        );
        assert!(matches!(
            corrupted.lookup(&arith_loc),
            Err(CoreBootError::PayloadChecksum { .. })
        ));
    }
}
