#![forbid(unsafe_code)]

//! Package a compiled BEAM application directory for embedding in a Rust
//! executable.
//!
//! Add `dreamvm-build` to `[build-dependencies]`, then call
//! [`pack_application`] after `erlc`, Mix, rebar3, Gleam, or another tool has
//! produced an OTP application directory. The archive uses the same format as
//! `dreamvm build` and is checked with DREAM's runtime validator.
//!
//! # Quick start
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::path::{Path, PathBuf};
//!
//! println!("cargo:rerun-if-changed=beam");
//!
//! // Compile the language project before this step. The selected directory is
//! // the application root: it contains ebin/my_app.app and optional priv/.
//! let application_root = Path::new("target/beam/my_app");
//! let archive = dreamvm_build::pack_application(
//!     "my_app",
//!     "1.2.3",
//!     application_root,
//! )?;
//! let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
//! std::fs::write(out_dir.join("my_app.zip"), archive)?;
//! # Ok(())
//! # }
//! ```
//!
//! # Main entry points
//!
//! - [`pack_application`] reads an application directory and returns the
//!   deterministic `Deflated` archive bytes validated by `dreamvm-core-code`.
//! - [`pack_application_with_options`] selects [`ArchiveCompression::Deflated`]
//!   or [`ArchiveCompression::Stored`] on the same archive format.
//! - [`PackApplicationError`] and [`ArchiveValidationError`] describe packaging
//!   and validation failures.
//!
//! # Related crates
//!
//! - `dreamvm-cli` implements `dreamvm build`, parsing `dreamvm.toml`,
//!   driving language compilers, and calling [`pack_application`] for each
//!   application.
//! - `dreamvm-core-code` validates embedded application archives at runtime
//!   through `EmbeddedApplication::from_zip_bytes` and `ApplicationBundle`.
//!
//! # Runtime stance
//!
//! Synchronous and build-time only. Returned bytes are deterministic when input
//! file contents are unchanged; host timestamps and permissions do not enter
//! the archive. Native libraries, object files, and executable `priv` resources
//! are rejected because an immutable archive cannot execute them on the target
//! host.

pub mod aot;
pub mod apps;
pub mod companion_stubs;
pub mod notices;
pub mod shake;
pub mod snapshot;
pub mod spec_check;
pub mod toolchain;
pub use aot::{
    AotBuildError, AotBuildMode, AotBundleReport, AotObjectArtifact, build_bundle_aot_frozen_atoms,
    compile_bundle_aot_objects, emit_aot_build_rs, emit_aot_build_rs_with_frozen_atoms,
    emit_aot_modules_rs, emit_aot_modules_rs_with_frozen_atoms, parse_aot_target_triple,
};
pub use apps::{AppBuildError, ErlangApp, GleamApp, MixApp};
pub use companion_stubs::{
    CompanionBuildError, CompanionExportSpec, CompanionModuleInput, is_spec_verified,
    pack_application_with_companions, stamp_spec_verified, synthesize_companion_beam,
    write_companion_stubs_to_ebin,
};
pub use notices::{
    BundledNotices, NOTICE_FILENAME, PackagedApplicationOutput, ROOT_NOTICE,
    THIRD_PARTY_NOTICES_FILENAME, pack_application_to_dir, third_party_notices_text,
    write_third_party_notices,
};
pub use shake::{
    AppArchiveInput, ShakeError, ShakeMode, ShakenAppArchive, TreeShakeReport,
    shake_bundle_archives, shake_single_beam_deep,
};
pub use snapshot::{
    SnapshotBuildError, capture_bundle_snapshot, capture_bundle_snapshot_rodata,
    capture_bundle_snapshot_rodata_with_support, capture_bundle_snapshot_with_support,
};
pub use spec_check::{
    BeamArtifactInput, ProjectSpecReport, SpecBuildError, SpecDiagnostic, SpecDiagnosticKind,
    VerifiedArtifact, discover_beam_artifacts, verify_beam_artifacts,
};

/// Compiles the Rust snippets in the application assembly reference.
///
/// The page becomes one item whose documentation is the page, so rustdoc runs
/// every `rust` block as a doctest. Filter it with
/// `cargo test -p dreamvm-build --doc doc_pages`.
#[cfg(doctest)]
mod doc_pages {
    #[doc = include_str!("../../../docs/reference/rust-sdk/assembly.md")]
    pub struct RefAssembly;
}
