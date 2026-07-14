//! Locate the OTP installation used by DREAM's toolchain-backed tests.
//!
//! [`OtpInstallation::discover`] follows the same rule as the public
//! `dreamvm-test` facade: use `DREAM_OTP_ROOT` when it names a directory,
//! otherwise ask the `erl` on `PATH` for `code:root_dir()`. The resulting
//! handle resolves reference tools and installed application code without
//! assuming a package manager or a contributor's home directory.
//!
//! This crate chooses an installation; it does not choose a version. DREAM's
//! reference version remains pinned in the workspace `mise.toml`, and release
//! preflight verifies that pin before running toolchain-backed coverage.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A discovered or explicitly selected OTP installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OtpInstallation {
    root: PathBuf,
}

impl OtpInstallation {
    /// Find an OTP installation from `DREAM_OTP_ROOT` or the `erl` on `PATH`.
    ///
    /// An invalid `DREAM_OTP_ROOT` does not hide a usable `erl`; both failures
    /// are retained in the final diagnostic when discovery fails.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::Discovery`] when neither source identifies
    /// an on-disk OTP root.
    pub fn discover() -> Result<Self, OtpToolchainError> {
        let environment_root = std::env::var_os("DREAM_OTP_ROOT").map(PathBuf::from);
        if let Some(root) = environment_root.as_deref()
            && root.is_dir()
        {
            return Ok(Self {
                root: root.to_path_buf(),
            });
        }

        let erl_result = query_erl_root();
        if let Ok(root) = erl_result {
            return Ok(Self { root });
        }

        Err(OtpToolchainError::Discovery {
            environment_root,
            erl_error: erl_result.expect_err("the success case returned above"),
        })
    }

    /// Select a known OTP root without reading environment variables or PATH.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::InvalidRoot`] when `root` is not a
    /// directory.
    pub fn from_root(root: impl Into<PathBuf>) -> Result<Self, OtpToolchainError> {
        let root = root.into();
        if !root.is_dir() {
            return Err(OtpToolchainError::InvalidRoot(root));
        }
        Ok(Self { root })
    }

    /// Return the selected OTP root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Find an executable under the installation's `bin` directory.
    ///
    /// `name` is a bare tool name such as `erlc` or `escript`.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::MissingExecutable`] when the path is not a
    /// regular file.
    pub fn executable(&self, name: &str) -> Result<PathBuf, OtpToolchainError> {
        let path = self.root.join("bin").join(name);
        if !path.is_file() {
            return Err(OtpToolchainError::MissingExecutable {
                name: name.to_owned(),
                root: self.root.clone(),
            });
        }
        Ok(path)
    }

    /// Return all installed OTP application `ebin` directories in stable order.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the installation's `lib` directory cannot be
    /// read, or [`OtpToolchainError::EmptyCodePath`] when it contains no
    /// application code directories.
    pub fn ebin_dirs(&self) -> Result<Vec<PathBuf>, OtpToolchainError> {
        let lib = self.root.join("lib");
        let entries = std::fs::read_dir(&lib)
            .map_err(|source| OtpToolchainError::ReadDir { path: lib, source })?;
        let mut ebins: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("ebin"))
            .filter(|path| path.is_dir())
            .collect();
        ebins.sort();
        if ebins.is_empty() {
            return Err(OtpToolchainError::EmptyCodePath(self.root.clone()));
        }
        Ok(ebins)
    }

    /// Find one installed OTP application's `ebin` directory.
    ///
    /// `app` is the application name without a version suffix, such as
    /// `stdlib` or `compiler`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the installation's `lib` directory cannot be
    /// read, or [`OtpToolchainError::MissingApplication`] when no matching
    /// application is installed.
    pub fn app_ebin(&self, app: &str) -> Result<PathBuf, OtpToolchainError> {
        let lib = self.root.join("lib");
        let entries = std::fs::read_dir(&lib)
            .map_err(|source| OtpToolchainError::ReadDir { path: lib, source })?;
        let versioned_prefix = format!("{app}-");
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == app || name.starts_with(&versioned_prefix))
                    && path.join("ebin").is_dir()
            })
            .map(|path| path.join("ebin"))
            .ok_or_else(|| OtpToolchainError::MissingApplication {
                app: app.to_owned(),
                root: self.root.clone(),
            })
    }
}

/// Failure while selecting or inspecting an OTP installation.
#[derive(Debug, thiserror::Error)]
pub enum OtpToolchainError {
    /// Neither configured discovery source identified a usable root.
    #[error(
        "no usable OTP installation found ({environment_detail}; querying `erl` on PATH failed: \
         {erl_error}); set DREAM_OTP_ROOT=<path> or put the `mise.toml`-pinned `erl` on PATH",
        environment_detail = environment_root.as_ref().map_or_else(
            || "DREAM_OTP_ROOT is unset".to_owned(),
            |root| format!("DREAM_OTP_ROOT={} is not a directory", root.display()),
        )
    )]
    Discovery {
        /// The configured root, when the environment variable was set.
        environment_root: Option<PathBuf>,
        /// Why the fallback `erl` query failed.
        erl_error: String,
    },

    /// An explicit root is not a directory.
    #[error("OTP root {} is not a directory", .0.display())]
    InvalidRoot(PathBuf),

    /// A required reference executable is absent.
    #[error(
        "OTP executable `{name}` is missing under {}; install the `mise.toml`-pinned OTP toolchain",
        root.display()
    )]
    MissingExecutable {
        /// Bare executable name.
        name: String,
        /// Selected OTP root.
        root: PathBuf,
    },

    /// The installation's library directory could not be inspected.
    #[error("cannot read OTP application directory {}: {source}", path.display())]
    ReadDir {
        /// Directory that could not be read.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: std::io::Error,
    },

    /// No OTP applications exposed an `ebin` directory.
    #[error("OTP root {} has no lib/*/ebin directories", .0.display())]
    EmptyCodePath(PathBuf),

    /// A named OTP application is absent.
    #[error("OTP application `{app}` is not installed under {}", root.display())]
    MissingApplication {
        /// Application name without a version suffix.
        app: String,
        /// Selected OTP root.
        root: PathBuf,
    },
}

fn query_erl_root() -> Result<PathBuf, String> {
    let output = Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("exit status {}: {}", output.status, stderr.trim()));
    }
    let stdout = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    let root = PathBuf::from(stdout.trim());
    if !root.is_dir() {
        return Err(format!(
            "reported root {} is not a directory",
            root.display()
        ));
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tools_and_application_code_from_an_explicit_root() {
        let temp = tempfile::tempdir().expect("temporary OTP root");
        std::fs::create_dir_all(temp.path().join("bin")).expect("bin directory");
        std::fs::write(temp.path().join("bin/erlc"), []).expect("erlc placeholder");
        std::fs::create_dir_all(temp.path().join("lib/stdlib-7.1/ebin"))
            .expect("stdlib code directory");
        std::fs::create_dir_all(temp.path().join("lib/compiler-10.0.1/ebin"))
            .expect("compiler code directory");

        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        assert_eq!(
            install.executable("erlc").unwrap(),
            temp.path().join("bin/erlc")
        );
        assert_eq!(
            install.app_ebin("stdlib").unwrap(),
            temp.path().join("lib/stdlib-7.1/ebin")
        );
        assert_eq!(
            install.ebin_dirs().unwrap(),
            vec![
                temp.path().join("lib/compiler-10.0.1/ebin"),
                temp.path().join("lib/stdlib-7.1/ebin"),
            ]
        );
    }

    #[test]
    fn missing_tool_names_the_selected_root() {
        let temp = tempfile::tempdir().expect("temporary OTP root");
        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        let error = install.executable("erlc").unwrap_err().to_string();
        assert!(error.contains("`erlc`"), "{error}");
        assert!(
            error.contains(&temp.path().display().to_string()),
            "{error}"
        );
        assert!(error.contains("mise.toml"), "{error}");
    }
}
