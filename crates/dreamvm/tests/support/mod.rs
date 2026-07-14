//! Shared support for toolchain-backed `dreamvm` integration tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation};

/// Discover OTP for an optional local test prerequisite.
///
/// An unavailable installation is reported and lets the caller skip. Once a
/// root is selected, its application code path is required: an incomplete
/// selected root is a configuration error, not an unavailable environment.
pub fn otp_root(context: &str) -> Option<PathBuf> {
    match OtpInstallation::discover() {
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
