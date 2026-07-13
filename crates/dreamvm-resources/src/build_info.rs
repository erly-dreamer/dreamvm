//! Process-wide build-info registry -- the truthful answer to "what native
//! crates does this binary carry."
//!
//! # Why this lives here
//!
//! `dreamvm build` (E1 assembly, `docs/rust-interop/07-assembly.md`) generates
//! a thin bin crate that links the operator's declared native crates in and
//! delegates to `dreamvm_cli::run()`. That generated `main` stamps the build
//! manifest + lockfile hashes into this registry BEFORE handing control to the
//! CLI, so a running node can answer `dreamvm:build_info/0` honestly: the plain
//! downloadable `dreamvm` binary (which never ran the generator) reports
//! `generated => false` and an empty native list; a `dreamvm build` output
//! reports the manifest/lockfile provenance and the exact crate set compiled
//! in.
//!
//! The registry lives at the resource tier (layer 5, sans-IO, pure data) rather
//! than in the CLI because it has two consumers on opposite sides of the layer
//! stack: the setter is the generated bin (via a `dreamvm-cli` re-export, layer
//! 9), and the reader is the `dreamvm:build_info/0` BIF (`dreamvm-bif-erlang`,
//! layer 6). A shared low crate both already depend on is the only home that
//! does not force an upward edge.
//!
//! First write wins (`OnceLock`); a second stamp is silently ignored, matching
//! the composition-root registration pattern used elsewhere in the binary
//! (the leaf-JIT factory install).

use std::sync::OnceLock;

/// One native crate compiled into the binary, as declared in the build
/// manifest.
///
/// `source` is the human-readable provenance the manifest carried -- a
/// registry version (`"1.3.0"`) or a git pin (`"git:<url>#<rev>"`) -- rendered
/// as a single string for display. The exact spelling is the generator's
/// concern; the registry stores whatever it was handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCrate {
    /// The crate name (the `name` field of a `[native].crates` entry).
    pub name: String,
    /// Human-readable provenance: a semver requirement or a `git:` pin.
    pub source: String,
}

/// The build provenance of a `dreamvm build` output.
///
/// Absent from the registry entirely for a plain (non-generated) binary; when
/// present, every field is populated by the generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildInfo {
    /// Runtime profile selected by the build manifest.
    pub runtime_profile: String,
    /// SHA-256 (lowercase hex) of the `dream.build.toml` the binary was built
    /// from.
    pub manifest_sha256: String,
    /// SHA-256 (lowercase hex) of the `Cargo.lock` committed beside the
    /// manifest -- the exact dependency closure that was compiled.
    pub lockfile_sha256: String,
    /// SHA-256 (lowercase hex) of the canonical embedded application archive,
    /// or `None` when the build manifest carries no application payload.
    pub application_sha256: Option<String>,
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
            manifest_sha256: "aa".into(),
            lockfile_sha256: "bb".into(),
            application_sha256: Some("app".into()),
            natives: vec![NativeCrate {
                name: "ex_tokenize_native".into(),
                source: "1.3.0".into(),
            }],
        });

        let got = build_info().expect("stamped");
        assert_eq!(got.manifest_sha256, "aa");
        assert_eq!(got.runtime_profile, "otp");
        assert_eq!(got.lockfile_sha256, "bb");
        assert_eq!(got.application_sha256.as_deref(), Some("app"));
        assert_eq!(
            got.natives,
            vec![NativeCrate {
                name: "ex_tokenize_native".into(),
                source: "1.3.0".into(),
            }]
        );

        // A second stamp is a no-op: the composition root wins, a stray later
        // call cannot rewrite the answer a running node gives.
        set_build_info(BuildInfo {
            runtime_profile: "minimal".into(),
            manifest_sha256: "cc".into(),
            lockfile_sha256: "dd".into(),
            application_sha256: None,
            natives: vec![],
        });
        assert_eq!(build_info().unwrap().manifest_sha256, "aa");
    }
}
