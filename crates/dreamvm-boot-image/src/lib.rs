//! Owns the internal, deterministic envelope for pre-lowered boot modules.
//!
//! This crate intentionally has no runnable workflow. It defines a synchronous,
//! sans-I/O artifact boundary consumed by the code server's exact embedded-
//! source admission path. No executable currently generates or carries a boot
//! image, so the capability remains internal rather than a runnable workflow.
//!
//! [`BootImage::build`] canonicalizes value-owned source and module metadata
//! around opaque relocatable payloads. [`BootImage::decode`] validates bounded
//! structural metadata and whole-body integrity without decoding those payloads.
//! [`BootImage::select_module`] distinguishes a structurally invalid artifact
//! from an exact-source applicability rejection and verifies only the selected
//! module payload.
//!
//! Source selection, raw fallback, atom admission, BIF/NIF binding, code-load
//! generations, I/O, and AOT remain outside this crate.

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
