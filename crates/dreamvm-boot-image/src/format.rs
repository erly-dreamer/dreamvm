use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use dreamvm_ir::{AtomAdmissionPlan, RELOCATABLE_IR_SCHEMA_VERSION};
use dreamvm_loader::{LoadedModuleInfo, RawBeamSha256};
use erly_symbols::{Atom, Mfa};
use sha2::{Digest, Sha256};

use crate::{
    ArchiveSha256, EntryPath, LocatorError, ModuleLocator, SourceIdentity, SourceLocator,
    SourceRole, VirtualRoot,
};

const MAGIC: &[u8; 8] = b"DREAMBI\0";
const FIXED_HEADER_BYTES: usize = 8 + 4 + 4 + 8 + 32;

/// Exact version of the boot-image envelope wire schema.
pub const BOOT_IMAGE_SCHEMA_VERSION: u32 = 1;
/// Current lowering-semantics applicability version.
pub const LOWERING_SEMANTICS_SCHEMA_VERSION: u32 = 1;
/// Current atom-plan applicability version.
pub const ATOM_PLAN_SCHEMA_VERSION: u32 = 1;
/// Current symbolic BIF-binding applicability version.
pub const BIF_BINDING_SCHEMA_VERSION: u32 = 2;
/// Current literal/ETF applicability version.
pub const LITERAL_ETF_SCHEMA_VERSION: u32 = 1;
/// Current type-fact projection applicability version.
pub const TYPE_FACT_SCHEMA_VERSION: u32 = 1;

/// Every schema dimension that can alter module decoding or binding semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaVersions {
    /// Exhaustive relocatable IR wire schema.
    pub ir_wire: u32,
    /// BEAM-to-IR lowering semantics.
    pub lowering_semantics: u32,
    /// Portable atom-image projection semantics.
    pub atom_plan: u32,
    /// Symbolic BIF identity and rebinding semantics.
    pub bif_binding: u32,
    /// Deterministic literal/ETF representation.
    pub literal_etf: u32,
    /// Projection and live trust policy for compiler type facts.
    pub type_facts: u32,
}

impl SchemaVersions {
    /// The exact schema dimensions produced by this revision.
    pub const CURRENT: Self = Self {
        ir_wire: RELOCATABLE_IR_SCHEMA_VERSION,
        lowering_semantics: LOWERING_SEMANTICS_SCHEMA_VERSION,
        atom_plan: ATOM_PLAN_SCHEMA_VERSION,
        bif_binding: BIF_BINDING_SCHEMA_VERSION,
        literal_etf: LITERAL_ETF_SCHEMA_VERSION,
        type_facts: TYPE_FACT_SCHEMA_VERSION,
    };
}

/// Value-owned applicability header for one image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootImageHeader {
    /// Component schema versions.
    pub schemas: SchemaVersions,
    /// Exact supported OTP release, such as `29.0.5`.
    pub otp_release: String,
}

/// One module and its opaque relocatable payload supplied to the encoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleInput {
    /// Exact source archive containing the raw BEAM entry.
    pub source: SourceIdentity,
    /// Canonical path inside that archive.
    pub entry: EntryPath,
    /// Exact digest of the accepted raw BEAM bytes.
    pub raw_beam_sha256: RawBeamSha256,
    /// Loader-owned durable module metadata.
    pub loaded: LoadedModuleInfo,
    /// Original `Type` chunk version, when present.
    pub type_chunk_version: Option<u32>,
    /// Identity-free projection of the complete portable atom image.
    pub atom_plan: AtomAdmissionPlan,
    /// Opaque `dreamvm-ir` relocatable module bytes.
    pub payload: Vec<u8>,
}

/// Value-owned directory metadata for one module payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleMetadata {
    locator: ModuleLocator,
    source: SourceIdentity,
    raw_beam_sha256: RawBeamSha256,
    loaded: LoadedModuleInfo,
    type_chunk_version: Option<u32>,
    atom_plan: AtomAdmissionPlan,
    payload_sha256: [u8; 32],
    payload_len: u64,
}

impl ModuleMetadata {
    /// Stable source and archive-entry coordinates.
    pub const fn locator(&self) -> &ModuleLocator {
        &self.locator
    }

    /// Exact paired source archive identity.
    pub const fn source(&self) -> &SourceIdentity {
        &self.source
    }

    /// Exact accepted raw BEAM digest.
    pub const fn raw_beam_sha256(&self) -> RawBeamSha256 {
        self.raw_beam_sha256
    }

    /// Loader-owned module name, OTP MD5, and optional `on_load` MFA.
    pub const fn loaded(&self) -> &LoadedModuleInfo {
        &self.loaded
    }

    /// Original source `Type` chunk version.
    pub const fn type_chunk_version(&self) -> Option<u32> {
        self.type_chunk_version
    }

    /// Identity-free projection of the complete portable atom image.
    pub const fn atom_plan(&self) -> &AtomAdmissionPlan {
        &self.atom_plan
    }

    /// SHA-256 of the opaque relocatable payload.
    pub const fn payload_sha256(&self) -> &[u8; 32] {
        &self.payload_sha256
    }

    /// Declared opaque payload length.
    pub const fn payload_len(&self) -> u64 {
        self.payload_len
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModuleEntry {
    metadata: ModuleMetadata,
    payload_offset: u64,
}

/// An owned, validated boot-image envelope.
///
/// Metadata is decoded eagerly because it is bounded and required for lookup.
/// Opaque module payloads remain in the owned canonical byte buffer and are
/// sliced only after a selected locator is requested.
#[derive(Debug, Clone)]
pub struct BootImage {
    bytes: Arc<[u8]>,
    header: BootImageHeader,
    sources: Vec<SourceIdentity>,
    modules: Vec<ModuleEntry>,
    payload_start: usize,
}

impl BootImage {
    /// Canonically encode unordered value inputs, then validate the result.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError`] when the inputs exceed a configured
    /// [`DecodeLimits`] bound, contain a duplicate or contradictory source or
    /// module identity, name an unknown source, or carry an `on_load` MFA that
    /// does not match the containing module. The same error is returned if the
    /// just-encoded bytes fail the round-trip decode validation.
    pub fn build(
        header: BootImageHeader,
        sources: Vec<SourceIdentity>,
        modules: Vec<ModuleInput>,
        limits: DecodeLimits,
    ) -> Result<Self, FormatError> {
        let bytes = encode_image(&header, sources, modules, limits)?;
        Self::decode(bytes, limits)
    }

    /// Decode and own a complete canonical envelope without decoding payloads.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError`] for an invalid magic byte, an unsupported
    /// envelope schema, non-zero header flags, truncation, trailing bytes, a
    /// body or payload checksum mismatch, any count or length that exceeds a
    /// [`DecodeLimits`] bound, a non-canonical source or module ordering, a
    /// duplicate source or module locator, an unknown tag, invalid UTF-8, or a
    /// non-canonical payload layout.
    ///
    /// # Panics
    ///
    /// Never panics. `cursor.fixed(32)` either fails with [`FormatError`] or
    /// returns a slice of exactly 32 bytes (see `Cursor::fixed`), so the
    /// `try_into::<[u8; 32]>()` conversion on the successful path always
    /// succeeds.
    pub fn decode(bytes: impl Into<Arc<[u8]>>, limits: DecodeLimits) -> Result<Self, FormatError> {
        let bytes = bytes.into();
        if bytes.len() > limits.max_image_bytes {
            return Err(FormatError::Limit {
                what: "image bytes",
                actual: bytes.len() as u64,
                limit: limits.max_image_bytes,
            });
        }
        if bytes.len() < FIXED_HEADER_BYTES {
            return Err(FormatError::Truncated);
        }
        let mut cursor = Cursor::new(&bytes);
        if cursor.fixed(8)? != MAGIC {
            return Err(FormatError::InvalidMagic);
        }
        let envelope = cursor.u32()?;
        if envelope != BOOT_IMAGE_SCHEMA_VERSION {
            return Err(FormatError::UnsupportedEnvelopeSchema(envelope));
        }
        let flags = cursor.u32()?;
        if flags != 0 {
            return Err(FormatError::HeaderFlags(flags));
        }
        let body_len_wire = cursor.u64()?;
        let body_len = cursor.host_size(body_len_wire, "body length")?;
        if body_len > limits.max_body_bytes {
            return Err(FormatError::Limit {
                what: "body bytes",
                actual: body_len as u64,
                limit: limits.max_body_bytes,
            });
        }
        let expected_body_sha: [u8; 32] = cursor.fixed(32)?.try_into().unwrap();
        if cursor.remaining() < body_len {
            return Err(FormatError::Truncated);
        }
        if cursor.remaining() > body_len {
            return Err(FormatError::TrailingBytes(cursor.remaining() - body_len));
        }
        let body = cursor.fixed(body_len)?;
        let actual_body_sha: [u8; 32] = Sha256::digest(body).into();
        if actual_body_sha != expected_body_sha {
            return Err(FormatError::BodyChecksum);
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

        Ok(Self {
            bytes,
            header,
            sources,
            modules,
            payload_start,
        })
    }

    /// Borrow the exact applicability header.
    pub const fn header(&self) -> &BootImageHeader {
        &self.header
    }

    /// Canonically ordered exact source identities.
    pub fn sources(&self) -> &[SourceIdentity] {
        &self.sources
    }

    /// Canonically ordered module directory metadata.
    pub fn modules(&self) -> impl ExactSizeIterator<Item = &ModuleMetadata> {
        self.modules.iter().map(|entry| &entry.metadata)
    }

    /// Borrow the exact canonical envelope bytes.
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Select one module by bounded binary search and verify only its payload.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError`] only when the recorded payload offset or length
    /// falls outside the owned byte buffer, or the sliced payload's SHA-256
    /// does not match the directory entry.
    pub fn lookup(
        &self,
        locator: &ModuleLocator,
    ) -> Result<Option<SelectedModule<'_>>, FormatError> {
        let Ok(index) = self
            .modules
            .binary_search_by(|entry| entry.metadata.locator.cmp(locator))
        else {
            return Ok(None);
        };
        let entry = &self.modules[index];
        let start = self
            .payload_start
            .checked_add(entry.payload_offset as usize)
            .ok_or(FormatError::HostSize("payload offset"))?;
        let length = usize::try_from(entry.metadata.payload_len)
            .map_err(|_| FormatError::HostSize("payload length"))?;
        let end = start
            .checked_add(length)
            .ok_or(FormatError::HostSize("payload end"))?;
        let payload = self
            .bytes
            .get(start..end)
            .ok_or(FormatError::PayloadBounds)?;
        let actual: [u8; 32] = Sha256::digest(payload).into();
        if actual != entry.metadata.payload_sha256 {
            return Err(FormatError::PayloadChecksum(locator.clone()));
        }
        Ok(Some(SelectedModule {
            metadata: &entry.metadata,
            payload,
        }))
    }
}

/// A selected directory entry and its verified opaque payload.
#[derive(Debug, Clone, Copy)]
pub struct SelectedModule<'a> {
    metadata: &'a ModuleMetadata,
    payload: &'a [u8],
}

impl<'a> SelectedModule<'a> {
    /// Value-owned directory metadata borrowed from the image.
    pub const fn metadata(self) -> &'a ModuleMetadata {
        self.metadata
    }

    /// Verified opaque relocatable module bytes.
    pub const fn payload(self) -> &'a [u8] {
        self.payload
    }
}

/// Hard correctness limits applied before allocation or slicing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum complete envelope size.
    pub max_image_bytes: usize,
    /// Maximum canonical body size.
    pub max_body_bytes: usize,
    /// Maximum bytes in each metadata section.
    pub max_metadata_bytes: usize,
    /// Maximum bytes in the combined opaque payload section.
    pub max_payload_bytes: usize,
    /// Maximum exact sources.
    pub max_sources: usize,
    /// Maximum module directory entries.
    pub max_modules: usize,
    /// Maximum UTF-8 string bytes.
    pub max_string_bytes: usize,
    /// Maximum atoms in one module admission plan.
    pub max_atoms_per_module: usize,
    /// Maximum bytes in one module payload.
    pub max_module_payload_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: 2 * 1024 * 1024 * 1024,
            max_body_bytes: 2 * 1024 * 1024 * 1024 - FIXED_HEADER_BYTES,
            max_metadata_bytes: 512 * 1024 * 1024,
            max_payload_bytes: 1536 * 1024 * 1024,
            max_sources: 16,
            max_modules: 1_048_576,
            max_string_bytes: 1024 * 1024,
            max_atoms_per_module: 1_048_576,
            max_module_payload_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Structural and integrity failures in the boot-image wire format.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// Header magic does not identify a DREAM boot image.
    #[error("invalid boot-image magic")]
    InvalidMagic,
    /// Only the exact current pre-1.0 envelope schema is accepted.
    #[error("unsupported boot-image envelope schema {0}")]
    UnsupportedEnvelopeSchema(u32),
    /// Reserved header bits must remain zero.
    #[error("non-zero boot-image header flags {0:#x}")]
    HeaderFlags(u32),
    /// Input ended before a declared field was complete.
    #[error("truncated boot image")]
    Truncated,
    /// Bytes remained outside the declared canonical envelope.
    #[error("{0} trailing bytes after boot image")]
    TrailingBytes(usize),
    /// A count or length exceeded a correctness limit.
    #[error("{what} {actual} exceeds limit {limit}")]
    Limit {
        /// Bounded field.
        what: &'static str,
        /// Decoded value.
        actual: u64,
        /// Configured maximum.
        limit: usize,
    },
    /// A wire size cannot fit the host address space.
    #[error("{0} does not fit the host address space")]
    HostSize(&'static str),
    /// A tagged schema value is unknown.
    #[error("unknown {kind} tag {tag}")]
    UnknownTag {
        /// Tagged type.
        kind: &'static str,
        /// Unknown value.
        tag: u32,
    },
    /// A string is not valid UTF-8.
    #[error("invalid UTF-8 in {0}")]
    InvalidUtf8(&'static str),
    /// A path violates the canonical source-locator rules.
    #[error(transparent)]
    Locator(#[from] LocatorError),
    /// The supported OTP release cannot be empty.
    #[error("empty supported OTP release")]
    EmptyOtpRelease,
    /// An atom is not valid canonical UTF-8 under OTP's cap.
    #[error("invalid atom in {0}")]
    InvalidAtom(&'static str),
    /// An atom admission plan repeats a name.
    #[error("duplicate atom {0:?} in admission plan")]
    DuplicateAtom(String),
    /// A section had bytes after its declared records.
    #[error("trailing bytes in {0}")]
    SectionTrailing(&'static str),
    /// Whole-body SHA-256 did not match the header.
    #[error("boot-image body checksum mismatch")]
    BodyChecksum,
    /// Selected opaque payload SHA-256 did not match its directory record.
    #[error("payload checksum mismatch for {0:?}")]
    PayloadChecksum(ModuleLocator),
    /// Sources were not encoded in canonical order.
    #[error("source table is not in canonical order")]
    NonCanonicalSourceOrder,
    /// Two source records use the same role and virtual root.
    #[error("duplicate or contradictory source identity for {0:?}")]
    DuplicateSource(SourceLocator),
    /// A module points at an absent source ordinal.
    #[error("module source ordinal {0} is out of range")]
    SourceOrdinal(u64),
    /// Modules were not encoded in canonical locator order.
    #[error("module directory is not in canonical order")]
    NonCanonicalModuleOrder,
    /// Two entries name the same source/path locator.
    #[error("duplicate module locator {0:?}")]
    DuplicateModule(ModuleLocator),
    /// A supplied module source does not match its table identity.
    #[error("module source identity contradicts source table for {0:?}")]
    ContradictorySource(SourceLocator),
    /// `on_load` does not name arity zero in the containing module.
    #[error("contradictory loaded module identity for {0}")]
    ContradictoryModule(String),
    /// A payload range extends beyond the payload section.
    #[error("module payload range is outside the payload section")]
    PayloadBounds,
    /// Two declared payload ranges overlap.
    #[error("module payload ranges overlap")]
    PayloadOverlap,
    /// Payload layout contains a gap or non-canonical offset.
    #[error("module payload layout is not canonical")]
    NonCanonicalPayloadLayout,
}

fn encode_image(
    header: &BootImageHeader,
    mut sources: Vec<SourceIdentity>,
    modules: Vec<ModuleInput>,
    limits: DecodeLimits,
) -> Result<Vec<u8>, FormatError> {
    validate_header(header, limits)?;
    if sources.len() > limits.max_sources {
        return Err(limit("source count", sources.len(), limits.max_sources));
    }
    sources.sort();
    let mut locators = BTreeSet::new();
    for source in &sources {
        if !locators.insert(source.locator()) {
            return Err(FormatError::DuplicateSource(source.locator().clone()));
        }
    }
    let source_by_locator: BTreeMap<&SourceLocator, _> = sources
        .iter()
        .enumerate()
        .map(|(index, source)| (source.locator(), (index, source)))
        .collect();

    if modules.len() > limits.max_modules {
        return Err(limit("module count", modules.len(), limits.max_modules));
    }
    let mut modules_with_ordinals = Vec::with_capacity(modules.len());
    for module in modules {
        validate_module_identity(&module.loaded)?;
        if module.atom_plan.len() > limits.max_atoms_per_module {
            return Err(limit(
                "atom plan count",
                module.atom_plan.len(),
                limits.max_atoms_per_module,
            ));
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
            return Err(FormatError::ContradictorySource(
                module.source.locator().clone(),
            ));
        };
        if *canonical_source != &module.source {
            return Err(FormatError::ContradictorySource(
                module.source.locator().clone(),
            ));
        }
        let locator = ModuleLocator::new(module.source.locator().clone(), module.entry.clone());
        modules_with_ordinals.push((*ordinal as u64, locator, module));
    }
    modules_with_ordinals.sort_by(|left, right| left.1.cmp(&right.1));
    for pair in modules_with_ordinals.windows(2) {
        if pair[0].1 == pair[1].1 {
            return Err(FormatError::DuplicateModule(pair[0].1.clone()));
        }
    }

    let mut envelope = Encoder::default();
    envelope.fixed(MAGIC);
    envelope.u32(BOOT_IMAGE_SCHEMA_VERSION);
    envelope.u32(0);
    let body_len_offset = envelope.len();
    envelope.u64(0);
    let body_sha_offset = envelope.len();
    envelope.fixed(&[0u8; 32]);
    let body_start = envelope.len();

    let metadata_len_offset = envelope.len();
    envelope.u64(0);
    let metadata_start = envelope.len();
    envelope.u32(header.schemas.ir_wire);
    envelope.u32(header.schemas.lowering_semantics);
    envelope.u32(header.schemas.atom_plan);
    envelope.u32(header.schemas.bif_binding);
    envelope.u32(header.schemas.literal_etf);
    envelope.u32(header.schemas.type_facts);
    envelope.string(&header.otp_release);
    let metadata_len = envelope.len() - metadata_start;
    if metadata_len > limits.max_metadata_bytes {
        return Err(limit(
            "metadata section",
            metadata_len,
            limits.max_metadata_bytes,
        ));
    }
    envelope.patch_u64(metadata_len_offset, metadata_len as u64);

    let source_section_len_offset = envelope.len();
    envelope.u64(0);
    let source_section_start = envelope.len();
    envelope.u64(sources.len() as u64);
    for source in &sources {
        envelope.u32(source.locator().role().wire_tag());
        envelope.string(source.locator().virtual_root().as_str());
        envelope.fixed(source.archive_sha256().as_bytes());
    }
    let source_section_len = envelope.len() - source_section_start;
    if source_section_len > limits.max_metadata_bytes {
        return Err(limit(
            "source section",
            source_section_len,
            limits.max_metadata_bytes,
        ));
    }
    envelope.patch_u64(source_section_len_offset, source_section_len as u64);

    let directory_len_offset = envelope.len();
    envelope.u64(0);
    let directory_start = envelope.len();
    envelope.u64(modules_with_ordinals.len() as u64);
    let mut total_payload_bytes: u64 = 0;
    for (source_ordinal, _, module) in &modules_with_ordinals {
        let payload_offset = total_payload_bytes;
        let payload_len = module.payload.len() as u64;
        total_payload_bytes = total_payload_bytes
            .checked_add(payload_len)
            .ok_or_else(|| limit("payload section", usize::MAX, limits.max_payload_bytes))?;
        let payload_sha: [u8; 32] = Sha256::digest(&module.payload).into();
        envelope.u64(*source_ordinal);
        envelope.string(module.entry.as_str());
        envelope.fixed(module.raw_beam_sha256.as_bytes());
        envelope.atom(&module.loaded.name);
        envelope.fixed(&module.loaded.md5);
        envelope.option_mfa(module.loaded.on_load.as_ref());
        envelope.option_u32(module.type_chunk_version);
        envelope.u64(module.atom_plan.len() as u64);
        for atom in module.atom_plan.atoms() {
            envelope.atom(atom);
        }
        envelope.u64(payload_offset);
        envelope.u64(payload_len);
        envelope.fixed(&payload_sha);
    }
    let directory_len = envelope.len() - directory_start;
    if directory_len > limits.max_metadata_bytes {
        return Err(limit(
            "module directory",
            directory_len,
            limits.max_metadata_bytes,
        ));
    }
    envelope.patch_u64(directory_len_offset, directory_len as u64);

    let payload_section_len = usize::try_from(total_payload_bytes)
        .map_err(|_| limit("payload section", usize::MAX, limits.max_payload_bytes))?;
    if payload_section_len > limits.max_payload_bytes {
        return Err(limit(
            "payload section",
            payload_section_len,
            limits.max_payload_bytes,
        ));
    }
    envelope.u64(total_payload_bytes);
    for (_, _, module) in modules_with_ordinals {
        envelope.fixed(&module.payload);
    }

    let body_len = envelope.len() - body_start;
    if body_len > limits.max_body_bytes {
        return Err(limit("body bytes", body_len, limits.max_body_bytes));
    }
    envelope.patch_u64(body_len_offset, body_len as u64);
    let body_sha: [u8; 32] = Sha256::digest(&envelope.as_slice()[body_start..]).into();
    envelope.patch_fixed(body_sha_offset, &body_sha);
    if envelope.len() > limits.max_image_bytes {
        return Err(limit("image bytes", envelope.len(), limits.max_image_bytes));
    }
    Ok(envelope.finish())
}

fn decode_header(bytes: &[u8], limits: DecodeLimits) -> Result<BootImageHeader, FormatError> {
    let mut cursor = Cursor::new(bytes);
    let schemas = SchemaVersions {
        ir_wire: cursor.u32()?,
        lowering_semantics: cursor.u32()?,
        atom_plan: cursor.u32()?,
        bif_binding: cursor.u32()?,
        literal_etf: cursor.u32()?,
        type_facts: cursor.u32()?,
    };
    let otp_release = cursor.string("OTP release", limits.max_string_bytes)?;
    cursor.end("metadata section")?;
    let header = BootImageHeader {
        schemas,
        otp_release,
    };
    validate_header(&header, limits)?;
    Ok(header)
}

fn validate_header(header: &BootImageHeader, limits: DecodeLimits) -> Result<(), FormatError> {
    if header.otp_release.is_empty() {
        return Err(FormatError::EmptyOtpRelease);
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

fn decode_sources(bytes: &[u8], limits: DecodeLimits) -> Result<Vec<SourceIdentity>, FormatError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count_with_min("source count", limits.max_sources, 44)?;
    let mut sources = Vec::with_capacity(count);
    let mut locators = BTreeSet::new();
    for _ in 0..count {
        let tag = cursor.u32()?;
        let role = SourceRole::from_wire_tag(tag).ok_or(FormatError::UnknownTag {
            kind: "source role",
            tag,
        })?;
        let root = VirtualRoot::new(cursor.text("virtual root", limits.max_string_bytes)?)?;
        let locator = SourceLocator::new(role, root);
        if !locators.insert(locator.clone()) {
            return Err(FormatError::DuplicateSource(locator));
        }
        let digest = ArchiveSha256::new(cursor.fixed(32)?.try_into().unwrap());
        let source = SourceIdentity::new(locator, digest);
        if sources.last().is_some_and(|previous| previous >= &source) {
            return Err(FormatError::NonCanonicalSourceOrder);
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
    limits: DecodeLimits,
) -> Result<Vec<ModuleEntry>, FormatError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count_with_min("module count", limits.max_modules, 130)?;
    let mut modules: Vec<ModuleEntry> = Vec::with_capacity(count);
    let mut expected_payload_offset = 0_u64;
    for _ in 0..count {
        let source_ordinal = cursor.u64()?;
        let source_index = usize::try_from(source_ordinal)
            .map_err(|_| FormatError::SourceOrdinal(source_ordinal))?;
        let source = sources
            .get(source_index)
            .ok_or(FormatError::SourceOrdinal(source_ordinal))?
            .clone();
        let entry = EntryPath::new(cursor.text("module entry", limits.max_string_bytes)?)?;
        let locator = ModuleLocator::new(source.locator().clone(), entry);
        if let Some(previous) = modules.last() {
            if previous.metadata.locator == locator {
                return Err(FormatError::DuplicateModule(locator));
            }
            if previous.metadata.locator > locator {
                return Err(FormatError::NonCanonicalModuleOrder);
            }
        }
        let raw_beam_sha256 = RawBeamSha256::new(cursor.fixed(32)?.try_into().unwrap());
        let name = cursor.atom("module name", limits.max_string_bytes)?;
        let md5 = cursor.fixed(16)?.try_into().unwrap();
        let on_load = cursor.option_mfa(limits.max_string_bytes)?;
        let loaded = LoadedModuleInfo { name, md5, on_load };
        validate_module_identity(&loaded)?;
        let type_chunk_version = cursor.option_u32()?;
        let atom_count =
            cursor.count_with_min("atom plan count", limits.max_atoms_per_module, 8)?;
        let mut atoms = Vec::with_capacity(atom_count);
        for _ in 0..atom_count {
            atoms.push(cursor.atom("atom admission plan", limits.max_string_bytes)?);
        }
        let atom_plan = AtomAdmissionPlan::new(atoms).map_err(|error| match error {
            dreamvm_ir::RelocatableCodecError::DuplicateAtom(atom) => {
                FormatError::DuplicateAtom(atom)
            }
            _ => FormatError::InvalidAtom("atom admission plan"),
        })?;
        let payload_offset = cursor.u64()?;
        let payload_len = cursor.u64()?;
        if payload_len > limits.max_module_payload_bytes as u64 {
            return Err(FormatError::Limit {
                what: "module payload bytes",
                actual: payload_len,
                limit: limits.max_module_payload_bytes,
            });
        }
        if payload_offset < expected_payload_offset {
            return Err(FormatError::PayloadOverlap);
        }
        if payload_offset > expected_payload_offset {
            return Err(FormatError::NonCanonicalPayloadLayout);
        }
        let payload_end = payload_offset
            .checked_add(payload_len)
            .ok_or(FormatError::PayloadBounds)?;
        if payload_end > payload_bytes as u64 {
            return Err(FormatError::PayloadBounds);
        }
        expected_payload_offset = payload_end;
        let payload_sha256 = cursor.fixed(32)?.try_into().unwrap();
        modules.push(ModuleEntry {
            metadata: ModuleMetadata {
                locator,
                source,
                raw_beam_sha256,
                loaded,
                type_chunk_version,
                atom_plan,
                payload_sha256,
                payload_len,
            },
            payload_offset,
        });
    }
    if expected_payload_offset != payload_bytes as u64 {
        return Err(FormatError::NonCanonicalPayloadLayout);
    }
    cursor.end("module directory")?;
    Ok(modules)
}

fn validate_module_identity(loaded: &LoadedModuleInfo) -> Result<(), FormatError> {
    if let Some(on_load) = &loaded.on_load
        && (on_load.module != loaded.name || on_load.arity != 0)
    {
        return Err(FormatError::ContradictoryModule(
            loaded.name.as_str().to_owned(),
        ));
    }
    Ok(())
}

fn limit(what: &'static str, actual: usize, limit: usize) -> FormatError {
    FormatError::Limit {
        what,
        actual: actual as u64,
        limit,
    }
}

#[derive(Debug, Default)]
struct Encoder(Vec<u8>);

impl Encoder {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }

    fn finish(self) -> Vec<u8> {
        self.0
    }

    fn fixed(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.fixed(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.fixed(&value.to_le_bytes());
    }

    fn string(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.fixed(value.as_bytes());
    }

    fn atom(&mut self, atom: &Atom) {
        self.string(atom.as_str());
    }

    fn option_u32(&mut self, value: Option<u32>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.u32(value);
            }
            None => self.u8(0),
        }
    }

    fn option_mfa(&mut self, value: Option<&Mfa>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.atom(&value.module);
                self.atom(&value.function);
                self.u32(value.arity);
            }
            None => self.u8(0),
        }
    }

    fn patch_fixed(&mut self, offset: usize, bytes: &[u8]) {
        self.0[offset..offset + bytes.len()].copy_from_slice(bytes);
    }

    fn patch_u64(&mut self, offset: usize, value: u64) {
        self.patch_fixed(offset, &value.to_le_bytes());
    }
}

#[derive(Debug)]
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    fn fixed(&mut self, length: usize) -> Result<&'a [u8], FormatError> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or(FormatError::Truncated)?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .ok_or(FormatError::Truncated)?;
        self.offset = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, FormatError> {
        Ok(self.fixed(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, FormatError> {
        Ok(u32::from_le_bytes(self.fixed(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, FormatError> {
        Ok(u64::from_le_bytes(self.fixed(8)?.try_into().unwrap()))
    }

    fn host_size(&self, value: u64, what: &'static str) -> Result<usize, FormatError> {
        usize::try_from(value).map_err(|_| FormatError::HostSize(what))
    }

    fn bounded_size(&mut self, what: &'static str, maximum: usize) -> Result<usize, FormatError> {
        let value = self.u64()?;
        let size = self.host_size(value, what)?;
        if size > maximum {
            return Err(FormatError::Limit {
                what,
                actual: value,
                limit: maximum,
            });
        }
        Ok(size)
    }

    fn count(&mut self, what: &'static str, maximum: usize) -> Result<usize, FormatError> {
        self.bounded_size(what, maximum)
    }

    fn count_with_min(
        &mut self,
        what: &'static str,
        maximum: usize,
        minimum_record_bytes: usize,
    ) -> Result<usize, FormatError> {
        let count = self.count(what, maximum)?;
        if count > self.remaining() / minimum_record_bytes {
            return Err(FormatError::Truncated);
        }
        Ok(count)
    }

    /// The borrowed text of a length-prefixed string field.
    fn text(&mut self, what: &'static str, maximum: usize) -> Result<&'a str, FormatError> {
        let length = self.bounded_size(what, maximum)?;
        let bytes = self.fixed(length)?;
        std::str::from_utf8(bytes).map_err(|_| FormatError::InvalidUtf8(what))
    }

    fn string(&mut self, what: &'static str, maximum: usize) -> Result<String, FormatError> {
        Ok(self.text(what, maximum)?.to_owned())
    }

    fn atom(&mut self, what: &'static str, maximum: usize) -> Result<Atom, FormatError> {
        let value = self.text(what, maximum)?;
        Atom::from_utf8(value.as_bytes()).map_err(|_| FormatError::InvalidAtom(what))
    }

    fn option_u32(&mut self) -> Result<Option<u32>, FormatError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u32()?)),
            tag => Err(FormatError::UnknownTag {
                kind: "optional u32",
                tag: u32::from(tag),
            }),
        }
    }

    fn option_mfa(&mut self, maximum: usize) -> Result<Option<Mfa>, FormatError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(Mfa::new(
                self.atom("on_load module", maximum)?,
                self.atom("on_load function", maximum)?,
                self.u32()?,
            ))),
            tag => Err(FormatError::UnknownTag {
                kind: "optional on_load MFA",
                tag: u32::from(tag),
            }),
        }
    }

    fn section(&mut self, what: &'static str, maximum: usize) -> Result<&'a [u8], FormatError> {
        let length = self.bounded_size(what, maximum)?;
        self.fixed(length)
    }

    fn end(&self, what: &'static str) -> Result<(), FormatError> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(FormatError::SectionTrailing(what))
        }
    }
}
