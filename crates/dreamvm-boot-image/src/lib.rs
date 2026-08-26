//! Build, encode, and validate the deterministic boot-image envelope for DREAM.
//!
//! This crate owns the synchronous, sans-I/O artifact boundary shared by the
//! build-time producer and the runtime admission path. A boot image is a
//! versioned envelope of pre-lowered relocatable IR modules paired with their
//! exact embedded runtime source archive, so a matching consumer can verify
//! provenance and reuse the pre-lowered payload instead of re-parsing and
//! re-lowering at cold start.
//!
//! # Quick start
//!
//! [`BootImage::build`] canonicalizes value-owned inputs into bytes, and
//! [`BootImage::decode`] reads them back without decoding the opaque payloads:
//!
//! ```
//! use dreamvm_boot_image::{
//!     ArchiveSha256, BootImage, BootImageHeader, DecodeLimits, EntryPath, ModuleInput,
//!     SchemaVersions, SourceIdentity, SourceLocator, SourceRole, VirtualRoot,
//! };
//! use dreamvm_ir::AtomAdmissionPlan;
//! use dreamvm_loader::{LoadedModuleInfo, RawBeamSha256};
//! use erly_symbols::Atom;
//!
//! let source = SourceIdentity::new(
//!     SourceLocator::new(
//!         SourceRole::OtpRuntime,
//!         VirtualRoot::new("/otp")?,
//!     ),
//!     ArchiveSha256::new([0x11; 32]),
//! );
//! let module = ModuleInput {
//!     source: source.clone(),
//!     entry: EntryPath::new("lib/a/ebin/a.beam")?,
//!     raw_beam_sha256: RawBeamSha256::new([0; 32]),
//!     loaded: LoadedModuleInfo {
//!         name: Atom::from_utf8(b"a")?,
//!         md5: [0; 16],
//!         on_load: None,
//!     },
//!     type_chunk_version: None,
//!     atom_plan: AtomAdmissionPlan::new(vec![Atom::from_utf8(b"a")?])?,
//!     payload: b"opaque-relocatable-bytes".to_vec(),
//! };
//! let header = BootImageHeader {
//!     schemas: SchemaVersions::CURRENT,
//!     otp_release: "29.0.5".to_owned(),
//! };
//! let image = BootImage::build(header, vec![source], vec![module], DecodeLimits::default())?;
//! let decoded = BootImage::decode(image.canonical_bytes(), DecodeLimits::default())?;
//! assert_eq!(decoded.modules().count(), 1);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Background: what a boot image is
//!
//! At cold start an Erlang/OTP runtime parses every `.beam` file on its boot
//! path and lowers each module to its own representation before execution
//! begins. A boot image captures that lowered output once at build time
//! alongside the exact compressed runtime archive it was produced from. The
//! envelope records per-module raw BEAM identity, loader metadata, the
//! identity-free projection of the complete portable atom image, and the
//! opaque relocatable payload. All are checksum-covered, so a consumer can
//! prove the pre-lowered bytes match a specific source before trusting them.
//!
//! The artifact is optional, and in the current production default its
//! activation path is dormant. Production runtime bundles do not exercise boot
//! image activation; boot proceeds from the paired raw BEAM, and the bounded
//! Stored archive is the production default for boot acceleration. This crate's
//! envelope, encoder, decoder, and admission checks remain available for
//! deterministic comparison and a future reactivation grounded in new
//! measurement; they are not on the production boot path today.
//!
//! # Main entry points
//!
//! - [`BootImage::build`] canonically encodes value-owned inputs and validates
//!   the result.
//! - [`BootImage::decode`] validates bounded structural metadata and whole-body
//!   integrity without decoding the opaque module payloads.
//! - [`BootImage::lookup`] selects one module by locator and verifies only its
//!   payload checksum.
//! - [`BootImage::select_source_module`] and [`BootImage::select_module`] run
//!   the non-mutating applicability and exact-source admission checks.
//!
//! # Related crates
//!
//! - `dreamvm-loader` owns BEAM parsing, the raw BEAM digest, and
//!   `LoadedModuleInfo`.
//! - `dreamvm-ir` owns the relocatable IR codec and portable atom image.
//! - `dreamvm-code-server` is the runtime admission consumer of these
//!   envelopes.
//! - `dreamvm-cli` is the deterministic producer.
//!
//! # Runtime stance
//!
//! Synchronous, deterministic, bounded, and sans-I/O. The crate parses and
//! constructs value-owned artifact metadata only. It performs no filesystem or
//! archive reads, atom admission, BIF/NIF binding, code publication, process
//! work, native invocation, or async scheduling. Source selection, raw
//! fallback, and code-load generations belong to the code server and scheduler.

#![forbid(unsafe_code)]

mod applicability;
mod format;
mod identity;

pub use applicability::{
    ApplicabilityRejection, ImageApplicability, ImageRequirements, ModuleApplicability,
    ModuleExpectation, ModuleRejection, SchemaDimension, SourceModuleExpectation,
};
pub use format::{
    ATOM_PLAN_SCHEMA_VERSION, BIF_BINDING_SCHEMA_VERSION, BOOT_IMAGE_SCHEMA_VERSION, BootImage,
    BootImageHeader, DecodeLimits, FormatError, LITERAL_ETF_SCHEMA_VERSION,
    LOWERING_SEMANTICS_SCHEMA_VERSION, ModuleInput, ModuleMetadata, SchemaVersions, SelectedModule,
    TYPE_FACT_SCHEMA_VERSION,
};
pub use identity::{
    ArchiveSha256, EntryPath, LocatorError, ModuleLocator, SourceIdentity, SourceLocator,
    SourceRole, VirtualRoot,
};
