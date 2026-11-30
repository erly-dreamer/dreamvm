//! Shared support for toolchain-backed `dreamvm` integration tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation};

/// Discover OTP for an optional local test prerequisite.
///
/// A machine without OTP is reported and lets the caller skip. An installed
/// OTP that is not the pinned release, or whose version cannot be read, is a
/// configuration error, as is a selected root without its application code
/// path: skipping would pass the test without running it.
pub fn otp_root(context: &str) -> Option<PathBuf> {
    match OtpInstallation::discover() {
        Ok(installation) => {
            installation
                .ebin_dirs()
                .unwrap_or_else(|error| panic!("{error}"));
            Some(installation.root().to_path_buf())
        }
        Err(error) if error.is_absent() => {
            eprintln!("SKIP {context}: {error}");
            None
        }
        Err(error) => panic!("{context}: {error}"),
    }
}

/// Resolve a required executable from a selected OTP root.
pub fn otp_executable(root: &Path, name: &str) -> PathBuf {
    OtpInstallation::from_root(root)
        .and_then(|installation| installation.executable(name))
        .unwrap_or_else(|error| panic!("{error}"))
}

/// Return every application `ebin` directory from a selected OTP root.
pub fn otp_ebin_dirs(root: &Path) -> Vec<PathBuf> {
    OtpInstallation::from_root(root)
        .and_then(|installation| installation.ebin_dirs())
        .unwrap_or_else(|error| panic!("{error}"))
}

/// Discover Elixir for an optional local test prerequisite.
///
/// As with OTP, a selected root must contain application code directories.
pub fn elixir_root(context: &str) -> Option<PathBuf> {
    match ElixirInstallation::discover() {
        Ok(installation) => {
            installation
                .ebin_dirs()
                .unwrap_or_else(|error| panic!("{error}"));
            Some(installation.root().to_path_buf())
        }
        Err(error) => {
            eprintln!("SKIP {context}: {error}");
            None
        }
    }
}

/// Return every application `ebin` directory from a selected Elixir root.
pub fn elixir_ebin_dirs(root: &Path) -> Vec<PathBuf> {
    ElixirInstallation::from_root(root)
        .and_then(|installation| installation.ebin_dirs())
        .unwrap_or_else(|error| panic!("{error}"))
}

/// Discover the acceptance Phoenix app's built `_build/prod/lib` tree.
///
/// `just acceptance-fixtures` populates this tree in two stages: `mix
/// deps.compile` writes one `ebin` per dependency, and a separate `mix
/// compile` builds `dream_acceptance` itself. An interrupted run therefore
/// leaves a tree that looks built -- every dependency is present -- while the
/// application under test has no `ebin` at all.
///
/// Selecting on the container directory alone accepts that half-built tree.
/// The probes then boot, `application:ensure_all_started(dream_acceptance)`
/// answers `{error, {dream_acceptance, {"no such file or directory",
/// "dream_acceptance.app"}}}`, and because a boot script discards every
/// `apply` return value the way OTP's `init:eval_script/2` does, nothing
/// observes that error. What surfaces instead is a missing `ac_tab` row or an
/// endpoint that never bound -- symptoms that read like VM defects.
///
/// So the marker is the artifact whose absence produced that error:
/// `dream_acceptance/ebin/dream_acceptance.app`, which `mix compile` writes
/// last. Without it the fixture recipe has not completed, the tree is unbuilt,
/// and the caller skips.
pub fn phoenix_build_root(context: &str) -> Option<PathBuf> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/phoenix_app/_build/prod/lib");
    let resolved = root
        .canonicalize()
        .ok()
        .filter(|resolved| resolved.is_dir());
    let Some(resolved) = resolved else {
        eprintln!(
            "SKIP {context}: acceptance Phoenix app not built ({} is absent). \
             Run `just acceptance-fixtures` first.",
            root.display()
        );
        return None;
    };

    let app_file = resolved
        .join("dream_acceptance")
        .join("ebin")
        .join("dream_acceptance.app");
    if !app_file.is_file() {
        eprintln!(
            "SKIP {context}: acceptance Phoenix app only partially built \
             ({} is absent, though its dependencies are present). \
             Run `just acceptance-fixtures` first.",
            app_file.display()
        );
        return None;
    }

    Some(resolved)
}
