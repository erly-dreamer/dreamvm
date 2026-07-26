//! Process-wide provenance for a `dreamvm build` generated executable.
//!
//! The generated `main` records its runtime profile, Rust target, manifest and
//! lockfile hashes, ordered application payloads, and native crates before
//! starting the CLI. `dreamvm:build_info/0` and crashdump capture read the same
//! immutable record. Plain distribution binaries do not register one.
//!
//! The registry is process-wide because it describes executable contents, not
//! mutable VM state. First write wins.

use std::sync::OnceLock;

/// One native crate compiled into the binary, as declared in the build
/// manifest.
///
/// `source` is the human-readable provenance the manifest carried, a
/// registry version (`"1.3.0"`) or a git pin (`"git:<url>#<rev>"`), rendered
/// as a single string for display. The exact spelling is the generator's
/// concern; the registry stores whatever it was handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCrate {
    /// The crate name (the `name` field of a `[native].crates` entry).
    pub name: String,
    /// Human-readable provenance: a semver requirement or a `git:` pin.
    pub source: String,
    /// Whether the assembly manifest selected DREAM's Rustler source shim for
    /// this crate.
    ///
    /// This records an explicit build choice. It does not claim that every
    /// linked symbol uses Rustler or that the crate conforms to the complete
    /// upstream Rustler API.
    pub rustler_shim: bool,
}

/// One already-built OTP application carried by an assembled binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationBuildInfo {
    /// OTP application name.
    pub name: String,
    /// Version verified against the application's `.app` resource.
    pub version: String,
    /// SHA-256 of the canonical application archive.
    pub sha256: String,
}

/// The build provenance of a `dreamvm build` output.
///
/// Absent from the registry entirely for a plain (non-generated) binary; when
/// present, every field is populated by the generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildInfo {
    /// Runtime profile selected by the build manifest.
    pub runtime_profile: String,
    /// SHA-256 of the exact compressed OTP archive, or `None` for `minimal`.
    pub otp_archive_sha256: Option<String>,
    /// SHA-256 of the exact compressed Elixir archive, or `None` unless the
    /// `elixir` profile is selected.
    pub elixir_archive_sha256: Option<String>,
    /// Rust target triple selected for the assembled executable.
    pub rust_target: String,
    /// SHA-256 (lowercase hex) of the `dream.build.toml` the binary was built
    /// from.
    pub manifest_sha256: String,
    /// SHA-256 (lowercase hex) of the `Cargo.lock` committed beside the
    /// manifest: the exact dependency closure that was compiled.
    pub lockfile_sha256: String,
    /// Ordered application payload provenance matching code-path order.
    pub applications: Vec<ApplicationBuildInfo>,
    /// SHA-256 over the ordered application identities and archive digests, or
    /// `None` when no applications are bundled.
    pub application_bundle_sha256: Option<String>,
    /// The native crates compiled in, in manifest order.
    pub natives: Vec<NativeCrate>,
}

static BUILD_INFO: OnceLock<BuildInfo> = OnceLock::new();

/// Stamp the build provenance. First write wins; later calls are ignored.
///
/// Called once by a `dreamvm build`-generated `main` before `dreamvm_cli::run`.
/// A plain binary never calls this, so [`build_info`] stays `None` and the BIF
/// reports a non-generated build.
pub fn set_build_info(info: BuildInfo) {
    let _ = BUILD_INFO.set(info);
}

/// The stamped build provenance, or `None` for a plain (non-generated) binary.
pub fn build_info() -> Option<&'static BuildInfo> {
    BUILD_INFO.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    // nextest runs each test in its own process, so the process-wide `OnceLock`
    // starts empty here regardless of sibling tests.
    #[test]
    fn set_then_get_round_trips_and_first_write_wins() {
        assert!(
            build_info().is_none(),
            "no provenance before the first stamp"
        );

        set_build_info(BuildInfo {
            runtime_profile: "otp".into(),
            otp_archive_sha256: Some("otp".into()),
            elixir_archive_sha256: None,
            rust_target: "x86_64-unknown-linux-gnu".into(),
            manifest_sha256: "aa".into(),
            lockfile_sha256: "bb".into(),
            applications: vec![ApplicationBuildInfo {
                name: "probe".into(),
                version: "1.0.0".into(),
                sha256: "app".into(),
            }],
            application_bundle_sha256: Some("bundle".into()),
            natives: vec![NativeCrate {
                name: "ex_tokenize_native".into(),
                source: "1.3.0".into(),
                rustler_shim: true,
            }],
        });

        let got = build_info().expect("stamped");
        assert_eq!(got.manifest_sha256, "aa");
        assert_eq!(got.runtime_profile, "otp");
        assert_eq!(got.otp_archive_sha256.as_deref(), Some("otp"));
        assert_eq!(got.elixir_archive_sha256, None);
        assert_eq!(got.rust_target, "x86_64-unknown-linux-gnu");
        assert_eq!(got.lockfile_sha256, "bb");
        assert_eq!(got.applications[0].sha256, "app");
        assert_eq!(got.application_bundle_sha256.as_deref(), Some("bundle"));
        assert_eq!(
            got.natives,
            vec![NativeCrate {
                name: "ex_tokenize_native".into(),
                source: "1.3.0".into(),
                rustler_shim: true,
            }]
        );

        // A second stamp is a no-op: the composition root wins, a stray later
        // call cannot rewrite the answer a running node gives.
        set_build_info(BuildInfo {
            runtime_profile: "minimal".into(),
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: "aarch64-unknown-linux-musl".into(),
            manifest_sha256: "cc".into(),
            lockfile_sha256: "dd".into(),
            applications: vec![],
            application_bundle_sha256: None,
            natives: vec![],
        });
        assert_eq!(build_info().unwrap().manifest_sha256, "aa");
    }
}
