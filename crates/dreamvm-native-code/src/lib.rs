//! Defines the stable vocabulary that DREAM's native-code producer, static
//! build assembly, and runtime binding will share.
//!
//! This crate intentionally has no execution example. It does not yet compile,
//! link, select, or invoke native code; presenting a runnable AOT workflow here
//! would claim a capability that does not exist.
//!
//! ## Background
//!
//! Native code cannot persist raw addresses from the process that compiled it.
//! DREAM therefore separates a call-scoped [`NativeFrame`], a VM-scoped
//! [`RuntimeCtx`], and a module-generation-scoped [`CodeCtx`]. Their concrete
//! layouts stay opaque while [`AbiHeader`] provides version and layout
//! negotiation at the boundary.
//!
//! ## Main concepts
//!
//! - [`NativeEntry`] and [`NativeTarget`] describe the two-argument entry ABI
//!   and its inseparable entry/context binding.
//! - [`HelperOrdinal`] and [`HelperSignatureId`] identify indirect runtime
//!   helpers without standardizing Rust symbol names.
//! - [`PersistentArtifactKey`] accepts only loader-owned raw BEAM identity and
//!   canonically fingerprints compiler, target, runtime, and schema inputs.
//! - [`ArtifactFunctionSymbol`] derives deterministic, portable linker names
//!   from the exact artifact digest and stable local function identity.
//! - [`TargetSpec::support`] reports the deliberately narrow initial target
//!   contract.
//! - [`StaticArtifactRegistration`] is an inert description of linked text. It
//!   neither installs a registry nor calls an entry.
//!
//! ## Related surfaces
//!
//! `dreamvm-loader` owns [`dreamvm_loader::BeamSourceIdentity`] and
//! [`dreamvm_loader::RawBeamSha256`]. Compiler lowering and native invocation
//! remain outside this crate.
//!
//! ## Runtime and limitations
//!
//! This crate is synchronous, sans-I/O, and contains no unsafe block. The
//! unsafe entry type records the caller's obligation, but this crate never
//! invokes it. Only deterministic baseline x86_64 Linux ELF is initially
//! supported; object emission and dynamic loading are absent.

#![forbid(unsafe_code)]

mod abi;
mod artifact;
mod helper;
mod registration;
mod symbol;
mod target;

pub use abi::{
    ABI_MAGIC, AbiCompatibilityError, AbiHeader, AbiKind, AbiLayout, AbiRequirement, AbiVersion,
    CodeCtx, HelperOrdinal, HelperSignatureId, NATIVE_ABI_VERSION, NativeEntry, NativeFrame,
    NativeTarget, RuntimeCtx,
};
pub use artifact::{
    ARTIFACT_KEY_ENCODING_VERSION, ArtifactDimensions, ArtifactKeyDigest, ArtifactSchemaVersions,
    CodegenPolicy, CompilerIdentity, Fingerprint, PersistentArtifactError, PersistentArtifactKey,
    RuntimeIdentity,
};
pub use helper::{
    FRAME_CODE_3_U64_TO_U64, HELPER_CATALOG_VERSION, HelperTableError, NativeHelper,
    RuntimeHelperBinding, UnknownHelperOrdinal, validate_runtime_helper_table,
};
pub use registration::{ArtifactEntryOrdinal, StaticArtifactRegistration, StaticEntryDescriptor};
pub use symbol::{
    ARTIFACT_SYMBOL_ENCODING_VERSION, ArtifactFunctionSymbol, NativeFunctionIdentity,
    NativeFunctionRole,
};
pub use target::{
    CpuProfile, Endianness, ObjectFormat, SupportedTarget, TargetSpec, UnsupportedTarget,
};
